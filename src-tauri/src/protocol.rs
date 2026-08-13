use crate::model::{DeviceId, Edge};
use serde::{Deserialize, Serialize};
use std::io;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const PROTOCOL_VERSION: u16 = 1;
pub const UDP_MAGIC: [u8; 4] = *b"LMN1";
pub const MAX_FRAME_SIZE: usize = 64 * 1024 * 1024;
pub const MAX_DATAGRAM_SIZE: usize = 65_507;

pub type SessionId = u64;
pub type TransferId = u64;
pub type Sequence = u64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WireMessage {
    Hello {
        version: u16,
        device_id: DeviceId,
        device_name: String,
        udp_port: u16,
    },
    AwaitingApproval,
    Approved {
        session_id: SessionId,
        device_id: DeviceId,
        device_name: String,
        udp_port: u16,
    },
    Rejected {
        reason: String,
    },
    Enter {
        session_id: SessionId,
        transfer_id: TransferId,
        edge: Edge,
        position: f64,
    },
    Ack {
        session_id: SessionId,
        transfer_id: TransferId,
    },
    Leave {
        session_id: SessionId,
        transfer_id: TransferId,
    },
    Input {
        session_id: SessionId,
        transfer_id: TransferId,
        sequence: Sequence,
        event: InputEvent,
    },
    Clipboard {
        session_id: SessionId,
        sequence: Sequence,
        payload: ClipboardPayload,
    },
    Ping {
        nonce: u64,
    },
    Pong {
        nonce: u64,
    },
}

impl WireMessage {
    pub fn hello(device_id: DeviceId, device_name: impl Into<String>, udp_port: u16) -> Self {
        Self::Hello {
            version: PROTOCOL_VERSION,
            device_id,
            device_name: device_name.into(),
            udp_port,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClipboardPayload {
    Text(String),
    Image {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InputEvent {
    Pointer(PointerEvent),
    Keyboard(KeyboardEvent),
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PointerEvent {
    Motion { time: u32, dx: f64, dy: f64 },
    Button { time: u32, button: u32, state: u32 },
    Axis { time: u32, axis: u8, value: f64 },
    AxisDiscrete120 { axis: u8, value: i32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum KeyboardEvent {
    Key {
        time: u32,
        key: u32,
        state: u8,
    },
    Modifiers {
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputDatagram {
    pub magic: [u8; 4],
    pub version: u16,
    pub session_id: SessionId,
    pub transfer_id: TransferId,
    pub sequence: Sequence,
    pub event: InputEvent,
}

impl InputDatagram {
    pub const fn new(
        session_id: SessionId,
        transfer_id: TransferId,
        sequence: Sequence,
        event: InputEvent,
    ) -> Self {
        Self {
            magic: UDP_MAGIC,
            version: PROTOCOL_VERSION,
            session_id,
            transfer_id,
            sequence,
            event,
        }
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.magic != UDP_MAGIC {
            return Err(ProtocolError::InvalidMagic(self.magic));
        }
        if self.version != PROTOCOL_VERSION {
            return Err(ProtocolError::UnsupportedVersion(self.version));
        }
        Ok(())
    }
}

impl From<input_event::Event> for InputEvent {
    fn from(event: input_event::Event) -> Self {
        match event {
            input_event::Event::Pointer(event) => Self::Pointer(event.into()),
            input_event::Event::Keyboard(event) => Self::Keyboard(event.into()),
        }
    }
}

impl From<InputEvent> for input_event::Event {
    fn from(event: InputEvent) -> Self {
        match event {
            InputEvent::Pointer(event) => Self::Pointer(event.into()),
            InputEvent::Keyboard(event) => Self::Keyboard(event.into()),
        }
    }
}

impl From<input_event::PointerEvent> for PointerEvent {
    fn from(event: input_event::PointerEvent) -> Self {
        match event {
            input_event::PointerEvent::Motion { time, dx, dy } => Self::Motion { time, dx, dy },
            input_event::PointerEvent::Button {
                time,
                button,
                state,
            } => Self::Button {
                time,
                button,
                state,
            },
            input_event::PointerEvent::Axis { time, axis, value } => {
                Self::Axis { time, axis, value }
            }
            input_event::PointerEvent::AxisDiscrete120 { axis, value } => {
                Self::AxisDiscrete120 { axis, value }
            }
        }
    }
}

impl From<PointerEvent> for input_event::PointerEvent {
    fn from(event: PointerEvent) -> Self {
        match event {
            PointerEvent::Motion { time, dx, dy } => Self::Motion { time, dx, dy },
            PointerEvent::Button {
                time,
                button,
                state,
            } => Self::Button {
                time,
                button,
                state,
            },
            PointerEvent::Axis { time, axis, value } => Self::Axis { time, axis, value },
            PointerEvent::AxisDiscrete120 { axis, value } => Self::AxisDiscrete120 { axis, value },
        }
    }
}

impl From<input_event::KeyboardEvent> for KeyboardEvent {
    fn from(event: input_event::KeyboardEvent) -> Self {
        match event {
            input_event::KeyboardEvent::Key { time, key, state } => Self::Key { time, key, state },
            input_event::KeyboardEvent::Modifiers {
                depressed,
                latched,
                locked,
                group,
            } => Self::Modifiers {
                depressed,
                latched,
                locked,
                group,
            },
        }
    }
}

impl From<KeyboardEvent> for input_event::KeyboardEvent {
    fn from(event: KeyboardEvent) -> Self {
        match event {
            KeyboardEvent::Key { time, key, state } => Self::Key { time, key, state },
            KeyboardEvent::Modifiers {
                depressed,
                latched,
                locked,
                group,
            } => Self::Modifiers {
                depressed,
                latched,
                locked,
                group,
            },
        }
    }
}

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("wire codec error: {0}")]
    Codec(#[from] bincode::Error),
    #[error("frame is {0} bytes, limit is {MAX_FRAME_SIZE}")]
    FrameTooLarge(usize),
    #[error("datagram is {0} bytes, limit is {MAX_DATAGRAM_SIZE}")]
    DatagramTooLarge(usize),
    #[error("invalid datagram magic: {0:?}")]
    InvalidMagic([u8; 4]),
    #[error("unsupported protocol version: {0}")]
    UnsupportedVersion(u16),
}

pub fn encode_wire_payload(message: &WireMessage) -> Result<Vec<u8>, ProtocolError> {
    let payload = bincode::serialize(message)?;
    if payload.len() > MAX_FRAME_SIZE {
        return Err(ProtocolError::FrameTooLarge(payload.len()));
    }
    Ok(payload)
}

pub fn decode_wire_payload(payload: &[u8]) -> Result<WireMessage, ProtocolError> {
    if payload.len() > MAX_FRAME_SIZE {
        return Err(ProtocolError::FrameTooLarge(payload.len()));
    }
    Ok(bincode::deserialize(payload)?)
}

pub async fn write_frame<W>(writer: &mut W, message: &WireMessage) -> Result<(), ProtocolError>
where
    W: AsyncWrite + Unpin,
{
    let payload = encode_wire_payload(message)?;
    writer
        .write_all(&(payload.len() as u32).to_be_bytes())
        .await?;
    writer.write_all(&payload).await?;
    Ok(())
}

pub async fn read_frame<R>(reader: &mut R) -> Result<Option<WireMessage>, ProtocolError>
where
    R: AsyncRead + Unpin,
{
    let mut length = [0_u8; 4];
    if reader.read(&mut length[..1]).await? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut length[1..]).await?;
    let length = u32::from_be_bytes(length) as usize;
    if length > MAX_FRAME_SIZE {
        return Err(ProtocolError::FrameTooLarge(length));
    }
    let mut payload = vec![0_u8; length];
    reader.read_exact(&mut payload).await?;
    decode_wire_payload(&payload).map(Some)
}

pub fn encode_datagram(datagram: &InputDatagram) -> Result<Vec<u8>, ProtocolError> {
    datagram.validate()?;
    let payload = bincode::serialize(datagram)?;
    if payload.len() > MAX_DATAGRAM_SIZE {
        return Err(ProtocolError::DatagramTooLarge(payload.len()));
    }
    Ok(payload)
}

pub fn decode_datagram(payload: &[u8]) -> Result<InputDatagram, ProtocolError> {
    if payload.len() > MAX_DATAGRAM_SIZE {
        return Err(ProtocolError::DatagramTooLarge(payload.len()));
    }
    let datagram: InputDatagram = bincode::deserialize(payload)?;
    datagram.validate()?;
    Ok(datagram)
}
