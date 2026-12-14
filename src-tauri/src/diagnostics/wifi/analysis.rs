use std::collections::VecDeque;

use serde_json::Value;

use super::{Check, Period};

const WINDOW_MS: u64 = 15 * 60 * 1000;
const ACTIVITY_TAIL_MS: u64 = 7_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Marker {
    Start,
    Active,
    Stop,
    Incoming,
    Local,
}

pub(super) struct Window {
    check: Check,
    gaps: Vec<(u64, u64)>,
}

impl Window {
    pub(super) fn collect(records: &VecDeque<Value>, now: u64) -> Self {
        let cutoff = now.saturating_sub(WINDOW_MS);
        let mut check = Check {
            checked_ms: now,
            since_ms: now,
            ..Default::default()
        };
        let mut gaps = Vec::new();
        for record in records {
            let Some(at) = record["unixMs"]
                .as_u64()
                .filter(|t| (cutoff..=now).contains(t))
            else {
                continue;
            };
            check.since_ms = check.since_ms.min(at);
            if record["kind"] == "sample" {
                check.motion_intervals += record["counters"]["motionIntervals"]
                    .as_u64()
                    .unwrap_or_default();
                continue;
            }
            if record["stage"] != "input.motion_gap" {
                continue;
            }
            let fields = &record["fields"];
            let (Some(read_gap), Some(source)) =
                (fields["readGapUs"].as_u64(), fields["sourceUs"].as_u64())
            else {
                continue;
            };
            let excess = read_gap.saturating_sub(source);
            if excess <= 16_000 {
                continue;
            }
            let end = at.saturating_sub(fields["queueUs"].as_u64().unwrap_or_default() / 1000);
            if end < cutoff {
                continue;
            }
            let start = end.saturating_sub(read_gap.div_ceil(1000)).max(cutoff);
            check.since_ms = check.since_ms.min(start);
            gaps.push((start, end));
            check.delays += 1;
            check.dragging += u64::from(fields["dragging"] == true);
            if let Some(kernel) = fields["kernelGapUs"].as_u64() {
                check.kernel_measured += 1;
                check.before_socket += u64::from(kernel.saturating_sub(source) > 16_000);
            }
            if excess > check.longest_us {
                check.longest_us = excess;
                check.longest_at_ms = Some(end);
            }
        }
        Self { check, gaps }
    }

    pub(super) fn has_activity(&self) -> bool {
        self.check.motion_intervals != 0 || !self.gaps.is_empty()
    }

    pub(super) fn compare(mut self, mut markers: Vec<(u64, Marker)>) -> Check {
        let check = &mut self.check;
        markers.sort_unstable_by_key(|v| v.0);
        let mut current = None;
        let mut last_seen = 0;
        let mut intervals = Vec::new();
        for &(at, marker) in &markers {
            if at > check.checked_ms {
                break;
            }
            match marker {
                Marker::Start | Marker::Active => {
                    if let Some(begin) = current
                        && marker == Marker::Start
                    {
                        intervals.push((begin, (last_seen + ACTIVITY_TAIL_MS).min(at)));
                        current = None;
                    }
                    current.get_or_insert(at);
                    last_seen = at;
                }
                Marker::Stop => {
                    if let Some(begin) = current.take() {
                        intervals.push((begin, at));
                    }
                }
                Marker::Incoming | Marker::Local => {}
            }
        }
        if let Some(begin) = current {
            intervals.push((begin, (last_seen + ACTIVITY_TAIL_MS).min(check.checked_ms)));
        }
        for (start, end) in intervals {
            if end <= check.since_ms || start >= end {
                continue;
            }
            let request = |kind| {
                markers.iter().any(|&(at, marker)| {
                    marker == kind && at >= start.saturating_sub(1000) && at < end
                })
            };
            check.periods.push(Period {
                from_ms: start.max(check.since_ms),
                until_ms: end,
                incoming_universal_control: request(Marker::Incoming),
                local_universal_control: request(Marker::Local),
                delays: 0,
            });
        }
        for (start, end) in self.gaps {
            if let Some(period) = check
                .periods
                .iter_mut()
                .find(|p| start < p.until_ms && end > p.from_ms)
            {
                period.delays += 1;
                check.overlaps += 1;
                check.incoming_overlaps += u64::from(period.incoming_universal_control);
            }
        }
        self.check
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn gap(at: u64) -> Value {
        json!({"unixMs":at, "stage":"input.motion_gap","fields":{
            "sourceUs":2000,"readGapUs":95000,"queueUs":1000,"kernelGapUs":94000,"dragging":true
        }})
    }

    #[test]
    fn compares_each_accepted_gap_once_even_when_the_reader_runs_after_shutdown() {
        let mut local = gap(120_000);
        local["fields"]["kernelGapUs"] = json!(2400);
        local["fields"]["dragging"] = json!(false);
        let rows = VecDeque::from([
            json!({"unixMs":80_000,"kind":"sample","counters":{"motionIntervals":123}}),
            gap(90_000),
            gap(99_000),
            gap(100_055),
            local,
        ]);
        let window = Window::collect(&rows, 130_000);
        assert!(window.has_activity());
        let check = window.compare(vec![
            (100_000, Marker::Stop),
            (94_000, Marker::Start),
            (94_500, Marker::Incoming),
            (94_500, Marker::Incoming),
            (95_000, Marker::Active),
        ]);
        assert_eq!(check.motion_intervals, 123);
        assert_eq!(check.delays, 4);
        assert_eq!(check.overlaps, 2);
        assert_eq!(check.incoming_overlaps, 2);
        assert_eq!(check.longest_us, 93_000);
        assert_eq!(check.before_socket, 3);
        assert_eq!(check.dragging, 3);
        assert_eq!(check.periods.len(), 1);
        assert!(!check.periods[0].local_universal_control);
    }

    #[test]
    fn incomplete_system_history_does_not_mark_every_later_delay() {
        let now = 2_000_000;
        let rows = VecDeque::from([gap(1), gap(now - 14_000), gap(now - 1000), gap(now + 1)]);
        let check = Window::collect(&rows, now).compare(vec![
            (now - 16_500, Marker::Local),
            (now - 16_000, Marker::Active),
            (now + 50, Marker::Stop),
        ]);
        assert_eq!(check.delays, 2);
        assert_eq!(check.overlaps, 1);
        assert_eq!(check.incoming_overlaps, 0);
        assert!(check.periods[0].local_universal_control);
        assert!(check.periods[0].until_ms < now);
    }

    #[test]
    fn no_data_is_distinct_from_no_matches() {
        let empty = Window::collect(&VecDeque::new(), 1);
        assert!(!empty.has_activity());
        let mut unknown = gap(1000);
        unknown["fields"]["kernelGapUs"] = Value::Null;
        let check = Window::collect(&VecDeque::from([unknown]), 1200)
            .compare(vec![(950, Marker::Incoming)]);
        assert_eq!(check.delays, 1);
        assert_eq!(check.kernel_measured, 0);
        assert_eq!(check.overlaps, 0);
        assert!(check.periods.is_empty());
    }
}
