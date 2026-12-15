use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use ring::hmac;
use sha2::{Digest, Sha256};

use super::{DeviceId, Feature, SessionId, Total};
use crate::protocol::KeyboardEvent;

pub(super) const CHARACTERISTIC: u128 = 0x85e53d46_52a7_4d0f_87f1_29a25c383662;
pub(super) const SIZE: usize = 44;
pub(crate) type Packet = [u8; SIZE];

pub(super) struct Channel {
    pub service: u128,
    key: LessSafeKey,
    keyboard: LessSafeKey,
    pub(super) proof: hmac::Key,
}

impl Channel {
    pub fn new(a: DeviceId, b: DeviceId, session: SessionId) -> Self {
        let material = Sha256::new()
            .chain_update(a.min(b).as_uuid().as_bytes())
            .chain_update(a.max(b).as_uuid().as_bytes())
            .chain_update(session.to_be_bytes());
        let uuid = material
            .clone()
            .chain_update(b"Mac Mirror BLE service v1")
            .finalize();
        let proof = material
            .clone()
            .chain_update(b"Mac Mirror BLE subscription v1")
            .finalize();
        let keyboard = material
            .clone()
            .chain_update(b"Mac Mirror BLE keyboard v1")
            .finalize();
        let key = material
            .chain_update(b"Mac Mirror BLE motion v1")
            .finalize();
        Self {
            service: u128::from_be_bytes(uuid[..16].try_into().unwrap()),
            key: LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &key).unwrap()),
            keyboard: LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &keyboard).unwrap()),
            proof: hmac::Key::new(hmac::HMAC_SHA256, &proof),
        }
    }

    #[cfg(any(windows, test))]
    pub fn challenge(&self, feature: Feature, nonce: u64) -> Packet {
        let mut frame = [0; SIZE];
        frame[..4].copy_from_slice(match feature {
            Feature::Mouse => b"MMB1",
            Feature::Keyboard => b"MMK1",
        });
        frame[4..12].copy_from_slice(&nonce.to_be_bytes());
        let tag = hmac::sign(&self.proof, &frame[..12]);
        frame[12..].copy_from_slice(tag.as_ref());
        frame
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn verify(&self, frame: &Packet) -> Option<(Feature, u64)> {
        let feature = match &frame[..4] {
            b"MMB1" => Feature::Mouse,
            b"MMK1" => Feature::Keyboard,
            _ => return None,
        };
        hmac::verify(&self.proof, &frame[..12], &frame[12..]).ok()?;
        Some((feature, u64::from_be_bytes(frame[4..12].try_into().ok()?)))
    }

    #[cfg(any(windows, test))]
    pub fn seal(&self, transfer: u64, seq: u64, time: u32, total: Total) -> Option<Packet> {
        let mut frame = [0; SIZE];
        frame[..8].copy_from_slice(&seq.to_be_bytes());
        frame[8..12].copy_from_slice(&time.to_be_bytes());
        frame[12..20].copy_from_slice(&total.x.to_be_bytes());
        frame[20..28].copy_from_slice(&total.y.to_be_bytes());
        let tag = self
            .key
            .seal_in_place_separate_tag(
                nonce(seq),
                Aad::from(transfer.to_be_bytes()),
                &mut frame[8..28],
            )
            .ok()?;
        frame[28..].copy_from_slice(tag.as_ref());
        Some(frame)
    }

    #[cfg(any(windows, test))]
    pub fn seal_key(
        &self,
        transfer: u64,
        seq: u64,
        previous: Option<u64>,
        event: KeyboardEvent,
    ) -> Option<Packet> {
        let mut frame = [0; SIZE];
        frame[..8].copy_from_slice(&seq.to_be_bytes());
        match event {
            KeyboardEvent::Key { time, key, state } => {
                frame[8] = 1;
                frame[9..13].copy_from_slice(&time.to_be_bytes());
                frame[13..17].copy_from_slice(&key.to_be_bytes());
                frame[17] = state;
            }
            KeyboardEvent::Modifiers {
                depressed,
                latched,
                locked,
                group,
            } => {
                frame[8] = 2;
                for (bytes, value) in frame[9..25]
                    .chunks_exact_mut(4)
                    .zip([depressed, latched, locked, group])
                {
                    bytes.copy_from_slice(&value.to_be_bytes());
                }
            }
        }
        let tag = self
            .keyboard
            .seal_in_place_separate_tag(
                nonce(seq),
                key_context(transfer, previous),
                &mut frame[8..28],
            )
            .ok()?;
        frame[28..].copy_from_slice(tag.as_ref());
        Some(frame)
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn open_key(
        &self,
        transfer: u64,
        previous: Option<u64>,
        mut frame: Packet,
    ) -> Option<(u64, KeyboardEvent)> {
        let seq = u64::from_be_bytes(frame[..8].try_into().ok()?);
        if seq == 0 || previous.is_some_and(|last| seq <= last) {
            return None;
        }
        let data = self
            .keyboard
            .open_in_place(nonce(seq), key_context(transfer, previous), &mut frame[8..])
            .ok()?;
        let field = |i: usize| u32::from_be_bytes(data[i..i + 4].try_into().unwrap());
        let event = match data[0] {
            1 if data[9] <= 2 => KeyboardEvent::Key {
                time: field(1),
                key: field(5),
                state: data[9],
            },
            2 => KeyboardEvent::Modifiers {
                depressed: field(1),
                latched: field(5),
                locked: field(9),
                group: field(13),
            },
            _ => return None,
        };
        Some((seq, event))
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn open(&self, transfer: u64, mut frame: Packet) -> Option<(u64, u32, Total)> {
        let seq = u64::from_be_bytes(frame[..8].try_into().ok()?);
        let data = self
            .key
            .open_in_place(
                nonce(seq),
                Aad::from(transfer.to_be_bytes()),
                &mut frame[8..],
            )
            .ok()?;
        let time = u32::from_be_bytes(data[..4].try_into().ok()?);
        let x = f64::from_be_bytes(data[4..12].try_into().ok()?);
        let y = f64::from_be_bytes(data[12..20].try_into().ok()?);
        (x.is_finite() && y.is_finite()).then_some((seq, time, Total { x, y }))
    }
}

fn key_context(transfer: u64, previous: Option<u64>) -> Aad<[u8; 16]> {
    let mut context = [0u8; 16];
    context[..8].copy_from_slice(&transfer.to_be_bytes());
    context[8..].copy_from_slice(&previous.unwrap_or(0).to_be_bytes());
    Aad::from(context)
}

fn nonce(seq: u64) -> Nonce {
    let mut bytes = [0; 12];
    bytes[4..].copy_from_slice(&seq.to_be_bytes());
    Nonce::assume_unique_for_key(bytes)
}
