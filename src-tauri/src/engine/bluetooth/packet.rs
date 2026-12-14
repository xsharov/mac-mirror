use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use ring::hmac;
use sha2::{Digest, Sha256};

use super::{DeviceId, SessionId, Total};

pub(super) const CHARACTERISTIC: u128 = 0x85e53d46_52a7_4d0f_87f1_29a25c383662;
pub(super) const SIZE: usize = 44;
pub(crate) type Packet = [u8; SIZE];

pub(super) struct Channel {
    pub service: u128,
    key: LessSafeKey,
    proof: hmac::Key,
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
        let key = material
            .chain_update(b"Mac Mirror BLE motion v1")
            .finalize();
        Self {
            service: u128::from_be_bytes(uuid[..16].try_into().unwrap()),
            key: LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &key).unwrap()),
            proof: hmac::Key::new(hmac::HMAC_SHA256, &proof),
        }
    }

    #[cfg(any(windows, test))]
    pub fn challenge(&self, nonce: u64) -> Packet {
        let mut frame = [0; SIZE];
        frame[..4].copy_from_slice(b"MMB1");
        frame[4..12].copy_from_slice(&nonce.to_be_bytes());
        let tag = hmac::sign(&self.proof, &frame[..12]);
        frame[12..].copy_from_slice(tag.as_ref());
        frame
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn verify(&self, frame: &Packet) -> Option<u64> {
        if !frame.starts_with(b"MMB1") {
            return None;
        }
        hmac::verify(&self.proof, &frame[..12], &frame[12..]).ok()?;
        Some(u64::from_be_bytes(frame[4..12].try_into().ok()?))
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

fn nonce(seq: u64) -> Nonce {
    let mut bytes = [0; 12];
    bytes[4..].copy_from_slice(&seq.to_be_bytes());
    Nonce::assume_unique_for_key(bytes)
}
