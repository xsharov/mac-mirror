use std::array;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::{FRAMES_PER_BLOCK, Packet, Stats, StereoBlock};

const CAPACITY_PACKETS: usize = 128;
const STREAM_TIMEOUT: Duration = Duration::from_secs(1);
const SILENCE: StereoBlock = [[0; 2]; FRAMES_PER_BLOCK];
const RATIO_PER_PACKET_ERROR: f64 = 0.000_5;
const MIN_SOURCE_RATIO: f64 = 0.995;
const MAX_SOURCE_RATIO: f64 = 1.005;
const PCM_SCALE: f32 = 1.0 / 32_768.0;

struct Slot {
    index: u64,
    frames: StereoBlock,
}

pub(crate) struct JitterBuffer {
    slots: [Option<Slot>; CAPACITY_PACKETS],
    stats: Arc<Stats>,
    target_packets: usize,
    ssrc: Option<u32>,
    reference_index: u64,
    reference_sequence: u16,
    next_index: u64,
    high_water: Option<u64>,
    buffered: usize,
    primed: bool,
    last_packet_at: Option<Instant>,
    current: StereoBlock,
    current_offset: usize,
    interpolation_left: [f32; 2],
    interpolation_right: [f32; 2],
    interpolation_phase: f64,
    interpolation_ready: bool,
}

impl JitterBuffer {
    pub(crate) fn new(stats: Arc<Stats>, target_packets: usize) -> Self {
        Self {
            slots: array::from_fn(|_| None),
            stats,
            target_packets: target_packets.clamp(1, CAPACITY_PACKETS - 1),
            ssrc: None,
            reference_index: 0,
            reference_sequence: 0,
            next_index: 0,
            high_water: None,
            buffered: 0,
            primed: false,
            last_packet_at: None,
            current: SILENCE,
            current_offset: FRAMES_PER_BLOCK,
            interpolation_left: [0.0; 2],
            interpolation_right: [0.0; 2],
            interpolation_phase: 0.0,
            interpolation_ready: false,
        }
    }

    pub(crate) fn push(&mut self, packet: Packet, now: Instant) {
        if self.ssrc != Some(packet.ssrc) {
            self.start_stream(packet.ssrc, packet.sequence, now);
        }
        let Some(index) = self.unwrap_sequence(packet.sequence) else {
            self.stats.late_packets.fetch_add(1, Ordering::Relaxed);
            return;
        };
        self.last_packet_at = Some(now);
        if self.primed && index < self.next_index {
            self.stats.late_packets.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if index.saturating_sub(self.next_index) >= CAPACITY_PACKETS as u64 {
            self.clear_slots();
            self.next_index = index;
            self.primed = false;
            self.reset_interpolation();
            self.stats.stream_resets.fetch_add(1, Ordering::Relaxed);
        }
        let position = index as usize % CAPACITY_PACKETS;
        if self.slots[position]
            .as_ref()
            .is_some_and(|slot| slot.index == index)
        {
            self.stats.duplicate_packets.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if self.slots[position].is_some() {
            self.stats.dropped_packets.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if self.high_water.is_some_and(|high| index < high) {
            self.stats.reordered_packets.fetch_add(1, Ordering::Relaxed);
        }
        self.slots[position] = Some(Slot {
            index,
            frames: packet.frames,
        });
        self.buffered += 1;
        self.high_water = Some(self.high_water.map_or(index, |high| high.max(index)));
        self.reference_index = index;
        self.reference_sequence = packet.sequence;
        self.stats.accepted_packets.fetch_add(1, Ordering::Relaxed);
        self.publish_buffered();
        if !self.primed && self.buffered >= self.target_packets {
            if let Some(first) = self.minimum_index() {
                self.next_index = first;
                self.primed = true;
            }
        }
    }

    pub(crate) fn tick(&mut self, now: Instant) {
        if self
            .last_packet_at
            .is_some_and(|last| now.saturating_duration_since(last) >= STREAM_TIMEOUT)
        {
            self.reset_stream(true);
        }
    }

    pub(crate) fn render(&mut self, output: &mut [[f32; 2]], now: Instant) {
        self.tick(now);
        for destination in output {
            if !self.prepare_interpolation() {
                *destination = [0.0; 2];
                continue;
            }
            let phase = self.interpolation_phase as f32;
            destination[0] = self.interpolation_left[0]
                + (self.interpolation_right[0] - self.interpolation_left[0]) * phase;
            destination[1] = self.interpolation_left[1]
                + (self.interpolation_right[1] - self.interpolation_left[1]) * phase;
            self.interpolation_phase += self.source_ratio();
            while self.interpolation_phase >= 1.0 {
                self.interpolation_phase -= 1.0;
                self.interpolation_left = self.interpolation_right;
                let Some(next) = self.next_source_frame() else {
                    self.reset_interpolation();
                    break;
                };
                self.interpolation_right = next;
            }
        }
    }

    fn prepare_interpolation(&mut self) -> bool {
        if self.interpolation_ready {
            return true;
        }
        let Some(left) = self.next_source_frame() else {
            return false;
        };
        let Some(right) = self.next_source_frame() else {
            self.reset_interpolation();
            return false;
        };
        self.interpolation_left = left;
        self.interpolation_right = right;
        self.interpolation_phase = 0.0;
        self.interpolation_ready = true;
        true
    }

    fn next_source_frame(&mut self) -> Option<[f32; 2]> {
        if self.current_offset == FRAMES_PER_BLOCK && !self.prepare_block() {
            return None;
        }
        let source = self.current[self.current_offset];
        self.current_offset += 1;
        Some([
            f32::from(source[0]) * PCM_SCALE,
            f32::from(source[1]) * PCM_SCALE,
        ])
    }

    fn prepare_block(&mut self) -> bool {
        self.current = SILENCE;
        self.current_offset = 0;
        if !self.primed {
            self.current_offset = FRAMES_PER_BLOCK;
            return false;
        }
        let index = self.next_index;
        let position = index as usize % CAPACITY_PACKETS;
        if self.slots[position]
            .as_ref()
            .is_some_and(|slot| slot.index == index)
        {
            if let Some(slot) = self.slots[position].take() {
                self.current = slot.frames;
                self.buffered -= 1;
                self.publish_buffered();
            }
        } else if self.has_future_packet(index) {
            self.stats.lost_packets.fetch_add(1, Ordering::Relaxed);
        } else {
            self.stats.underrun_packets.fetch_add(1, Ordering::Relaxed);
            self.primed = false;
            self.reset_interpolation();
            return false;
        }
        self.next_index = self.next_index.saturating_add(1);
        true
    }

    fn source_ratio(&self) -> f64 {
        let packet_error = self.buffered as isize - self.target_packets as isize;
        (1.0 + packet_error as f64 * RATIO_PER_PACKET_ERROR)
            .clamp(MIN_SOURCE_RATIO, MAX_SOURCE_RATIO)
    }

    fn reset_interpolation(&mut self) {
        self.current = SILENCE;
        self.current_offset = FRAMES_PER_BLOCK;
        self.interpolation_left = [0.0; 2];
        self.interpolation_right = [0.0; 2];
        self.interpolation_phase = 0.0;
        self.interpolation_ready = false;
    }

    fn start_stream(&mut self, ssrc: u32, sequence: u16, now: Instant) {
        let replacing = self.ssrc.is_some();
        self.reset_stream(replacing);
        self.ssrc = Some(ssrc);
        self.reference_sequence = sequence;
        self.reference_index = 0;
        self.next_index = 0;
        self.last_packet_at = Some(now);
        self.stats.active_ssrc.store(ssrc, Ordering::Relaxed);
        self.stats.active.store(true, Ordering::Release);
    }

    fn reset_stream(&mut self, count_reset: bool) {
        self.clear_slots();
        self.ssrc = None;
        self.reference_index = 0;
        self.reference_sequence = 0;
        self.next_index = 0;
        self.high_water = None;
        self.primed = false;
        self.last_packet_at = None;
        self.reset_interpolation();
        self.stats.active.store(false, Ordering::Release);
        if count_reset {
            self.stats.stream_resets.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn clear_slots(&mut self) {
        for slot in &mut self.slots {
            *slot = None;
        }
        self.buffered = 0;
        self.publish_buffered();
    }

    fn unwrap_sequence(&self, sequence: u16) -> Option<u64> {
        let delta = sequence.wrapping_sub(self.reference_sequence);
        if delta == 0x8000 {
            return None;
        }
        if delta < 0x8000 {
            self.reference_index.checked_add(u64::from(delta))
        } else {
            self.reference_index
                .checked_sub(u64::from(0_u16.wrapping_sub(delta)))
        }
    }

    fn minimum_index(&self) -> Option<u64> {
        self.slots.iter().flatten().map(|slot| slot.index).min()
    }

    fn has_future_packet(&self, index: u64) -> bool {
        self.slots.iter().flatten().any(|slot| slot.index > index)
    }

    fn publish_buffered(&self) {
        self.stats
            .buffered_packets
            .store(self.buffered, Ordering::Relaxed);
    }
}
