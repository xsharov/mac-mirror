use serde::{Deserialize, Serialize};
use std::error::Error;
use std::fmt::{Display, Formatter};

pub mod microphone;

pub const RTP_VERSION: u8 = 2;
pub const PAYLOAD_TYPE: u8 = 96;
pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
pub const FRAMES_PER_PACKET: usize = 240;
pub const RTP_HEADER_BYTES: usize = 12;
pub const PAYLOAD_BYTES: usize = FRAMES_PER_PACKET * CHANNELS * size_of::<i16>();
pub const PACKET_BYTES: usize = RTP_HEADER_BYTES + PAYLOAD_BYTES;
pub const MEDIA_COMMAND_PACKET_BYTES: usize = 6;
pub type StereoBlock = [[i16; CHANNELS]; FRAMES_PER_PACKET];

const MEDIA_COMMAND_MAGIC: [u8; 4] = *b"AMMC";
const MEDIA_COMMAND_VERSION: u8 = 1;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MediaCommand {
    Previous,
    PlayPause,
    Next,
}

impl MediaCommand {
    const fn code(self) -> u8 {
        match self {
            Self::Previous => 1,
            Self::PlayPause => 2,
            Self::Next => 3,
        }
    }

    const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Previous),
            2 => Some(Self::PlayPause),
            3 => Some(Self::Next),
            _ => None,
        }
    }
}

pub fn encode_media_command(command: MediaCommand) -> [u8; MEDIA_COMMAND_PACKET_BYTES] {
    let mut packet = [0_u8; MEDIA_COMMAND_PACKET_BYTES];
    packet[..4].copy_from_slice(&MEDIA_COMMAND_MAGIC);
    packet[4] = MEDIA_COMMAND_VERSION;
    packet[5] = command.code();
    packet
}

pub fn decode_media_command(packet: &[u8]) -> Result<MediaCommand, MediaCommandError> {
    if packet.len() != MEDIA_COMMAND_PACKET_BYTES {
        return Err(MediaCommandError::WrongLength {
            expected: MEDIA_COMMAND_PACKET_BYTES,
            actual: packet.len(),
        });
    }
    if packet[..4] != MEDIA_COMMAND_MAGIC {
        return Err(MediaCommandError::WrongMagic);
    }
    if packet[4] != MEDIA_COMMAND_VERSION {
        return Err(MediaCommandError::UnsupportedVersion(packet[4]));
    }
    MediaCommand::from_code(packet[5]).ok_or(MediaCommandError::UnknownCommand(packet[5]))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaCommandError {
    WrongLength { expected: usize, actual: usize },
    WrongMagic,
    UnsupportedVersion(u8),
    UnknownCommand(u8),
}

impl Display for MediaCommandError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WrongLength { expected, actual } => {
                write!(
                    formatter,
                    "expected {expected} media command bytes, received {actual}"
                )
            }
            Self::WrongMagic => formatter.write_str("invalid media command marker"),
            Self::UnsupportedVersion(version) => {
                write!(formatter, "unsupported media command version {version}")
            }
            Self::UnknownCommand(command) => write!(formatter, "unknown media command {command}"),
        }
    }
}

impl Error for MediaCommandError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PacketHeader {
    pub sequence: u16,
    pub timestamp: u32,
    pub ssrc: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedPacket {
    pub header: PacketHeader,
    pub frames: StereoBlock,
}

pub fn encode_packet(
    header: PacketHeader,
    frames: &StereoBlock,
    destination: &mut [u8; PACKET_BYTES],
) -> Result<(), PacketError> {
    if header.ssrc == 0 {
        return Err(PacketError::ZeroSsrc);
    }
    destination[0] = RTP_VERSION << 6;
    destination[1] = PAYLOAD_TYPE;
    destination[2..4].copy_from_slice(&header.sequence.to_be_bytes());
    destination[4..8].copy_from_slice(&header.timestamp.to_be_bytes());
    destination[8..12].copy_from_slice(&header.ssrc.to_be_bytes());
    for (source, target) in frames
        .iter()
        .zip(destination[RTP_HEADER_BYTES..].chunks_exact_mut(4))
    {
        target[..2].copy_from_slice(&source[0].to_be_bytes());
        target[2..].copy_from_slice(&source[1].to_be_bytes());
    }
    Ok(())
}

pub fn decode_packet(packet: &[u8]) -> Result<DecodedPacket, PacketError> {
    if packet.len() != PACKET_BYTES {
        return Err(PacketError::WrongLength {
            expected: PACKET_BYTES,
            actual: packet.len(),
        });
    }
    if packet[0] != RTP_VERSION << 6 {
        return Err(PacketError::UnsupportedHeader);
    }
    if packet[1] != PAYLOAD_TYPE {
        return Err(PacketError::WrongPayloadType(packet[1] & 0x7f));
    }
    let ssrc = u32::from_be_bytes(packet[8..12].try_into().expect("fixed RTP field"));
    if ssrc == 0 {
        return Err(PacketError::ZeroSsrc);
    }
    let mut frames = [[0_i16; CHANNELS]; FRAMES_PER_PACKET];
    for (source, target) in packet[RTP_HEADER_BYTES..]
        .chunks_exact(4)
        .zip(frames.iter_mut())
    {
        target[0] = i16::from_be_bytes([source[0], source[1]]);
        target[1] = i16::from_be_bytes([source[2], source[3]]);
    }
    Ok(DecodedPacket {
        header: PacketHeader {
            sequence: u16::from_be_bytes(packet[2..4].try_into().expect("fixed RTP field")),
            timestamp: u32::from_be_bytes(packet[4..8].try_into().expect("fixed RTP field")),
            ssrc,
        },
        frames,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PacketError {
    ZeroSsrc,
    WrongLength { expected: usize, actual: usize },
    UnsupportedHeader,
    WrongPayloadType(u8),
}

impl Display for PacketError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ZeroSsrc => formatter.write_str("SSRC must be nonzero"),
            Self::WrongLength { expected, actual } => {
                write!(
                    formatter,
                    "expected {expected} packet bytes, received {actual}"
                )
            }
            Self::UnsupportedHeader => formatter.write_str("unsupported RTP header"),
            Self::WrongPayloadType(actual) => {
                write!(
                    formatter,
                    "expected payload type {PAYLOAD_TYPE}, received {actual}"
                )
            }
        }
    }
}

impl Error for PacketError {}
