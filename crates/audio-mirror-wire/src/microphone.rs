pub const SAMPLES: usize = 480;
pub const PACKET_SIZE: usize = 10 + SAMPLES * 2;
pub type Samples = [i16; SAMPLES];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub stream: u32,
    pub token: u32,
    pub enabled: bool,
}

impl Request {
    pub fn encode(self) -> [u8; 13] {
        let mut bytes = [0; 13];
        bytes[..4].copy_from_slice(b"AMR1");
        bytes[4..8].copy_from_slice(&self.stream.to_be_bytes());
        bytes[8..12].copy_from_slice(&self.token.to_be_bytes());
        bytes[12] = self.enabled.into();
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != 13 || !bytes.starts_with(b"AMR1") || bytes[12] > 1 {
            return None;
        }
        let stream = u32::from_be_bytes(bytes[4..8].try_into().ok()?);
        let token = u32::from_be_bytes(bytes[8..12].try_into().ok()?);
        (stream != 0 && token != 0).then_some(Self {
            stream,
            token,
            enabled: bytes[12] == 1,
        })
    }
}

pub fn encode(token: u32, sequence: u16, samples: &Samples) -> [u8; PACKET_SIZE] {
    let mut bytes = [0; PACKET_SIZE];
    bytes[..4].copy_from_slice(b"AMV1");
    bytes[4..8].copy_from_slice(&token.to_be_bytes());
    bytes[8..10].copy_from_slice(&sequence.to_be_bytes());
    for (sample, target) in samples.iter().zip(bytes[10..].chunks_exact_mut(2)) {
        target.copy_from_slice(&sample.to_le_bytes());
    }
    bytes
}

pub fn decode(bytes: &[u8], token: u32) -> Option<(u16, Samples)> {
    if bytes.len() != PACKET_SIZE
        || !bytes.starts_with(b"AMV1")
        || token == 0
        || bytes[4..8] != token.to_be_bytes()
    {
        return None;
    }
    let sequence = u16::from_be_bytes([bytes[8], bytes[9]]);
    let mut samples = [0; SAMPLES];
    for (sample, source) in samples.iter_mut().zip(bytes[10..].chunks_exact(2)) {
        *sample = i16::from_le_bytes([source[0], source[1]]);
    }
    Some((sequence, samples))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_require_a_specific_stream_and_token() {
        for enabled in [false, true] {
            let request = Request {
                stream: 7,
                token: 9,
                enabled,
            };
            let mut bytes = request.encode();
            assert_eq!(Request::decode(&bytes), Some(request));
            assert_eq!(Request::decode(&bytes[..12]), None);
            bytes[12] = 2;
            assert_eq!(Request::decode(&bytes), None);
            assert_eq!(
                Request::decode(
                    &Request {
                        token: 0,
                        ..request
                    }
                    .encode()
                ),
                None
            );
        }
    }

    #[test]
    fn voice_is_bound_to_the_request_and_separate_from_playback() {
        let samples = std::array::from_fn(|i| (i as i16).wrapping_mul(1234));
        let packet = encode(42, u16::MAX, &samples);
        assert_eq!(decode(&packet, 42), Some((u16::MAX, samples)));
        assert_eq!(decode(&packet, 41), None);
        assert_eq!(decode(&packet[..PACKET_SIZE - 1], 42), None);
        assert!(super::super::decode_packet(&packet).is_err());
        assert!(super::super::decode_media_command(&packet).is_err());
    }
}
