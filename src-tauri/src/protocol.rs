use crate::{
    file_transfer::{TransferBinding, TransferId as FileTransferId},
    model::{DeviceId, Edge},
};
use serde::{Deserialize, Serialize};
use std::{io, ops::Deref};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

mod handshake;
pub use handshake::{
    MAX_DEVICE_NAME_BYTES, MAX_HANDSHAKE_FRAME_SIZE, handshake_device_name, read_handshake_frame,
    validate_device_name, write_handshake_frame,
};

pub const PROTOCOL_VERSION: u16 = 3;
pub const UDP_MAGIC: [u8; 4] = *b"LMN1";
pub const MAX_FRAME_SIZE: usize = 64 * 1024 * 1024;
pub const MAX_DATAGRAM_SIZE: usize = 51;

const DATAGRAM_HEADER_SIZE: usize = 30;
const DATAGRAM_EVENT_OFFSET: usize = DATAGRAM_HEADER_SIZE;
const MOTION_TAG: u8 = 0;
const BUTTON_TAG: u8 = 1;
const AXIS_TAG: u8 = 2;
const AXIS_DISCRETE_120_TAG: u8 = 3;
const KEY_TAG: u8 = 4;
const MODIFIERS_TAG: u8 = 5;
const MOTION_DATAGRAM_SIZE: usize = DATAGRAM_HEADER_SIZE + 1 + 4 + 8 + 8;
const BUTTON_DATAGRAM_SIZE: usize = DATAGRAM_HEADER_SIZE + 1 + 4 + 4 + 4;
const AXIS_DATAGRAM_SIZE: usize = DATAGRAM_HEADER_SIZE + 1 + 4 + 1 + 8;
const AXIS_DISCRETE_120_DATAGRAM_SIZE: usize = DATAGRAM_HEADER_SIZE + 1 + 1 + 4;
const KEY_DATAGRAM_SIZE: usize = DATAGRAM_HEADER_SIZE + 1 + 4 + 4 + 1;
const MODIFIERS_DATAGRAM_SIZE: usize = DATAGRAM_HEADER_SIZE + 1 + 4 + 4 + 4 + 4;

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
    FileOffer {
        binding: TransferBinding,
        trigger: FileTransferTrigger,
        sequence: Option<Sequence>,
        items: Vec<FileOfferItem>,
    },
    FileAccept {
        session_id: SessionId,
        transfer_id: FileTransferId,
    },
    FileReject {
        session_id: SessionId,
        transfer_id: FileTransferId,
        reason: String,
    },
    FileCancel {
        session_id: SessionId,
        transfer_id: FileTransferId,
    },
    FileFailed {
        session_id: SessionId,
        transfer_id: FileTransferId,
        reason: String,
    },
    TransferHello {
        binding: TransferBinding,
    },
    Ping {
        nonce: u64,
    },
    Pong {
        nonce: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FileTransferTrigger {
    Clipboard,
    DragDrop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileOfferItem {
    pub name: String,
    pub is_directory: bool,
    pub size: Option<u64>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodedInputDatagram {
    bytes: [u8; MAX_DATAGRAM_SIZE],
    len: u8,
}

impl EncodedInputDatagram {
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

impl AsRef<[u8]> for EncodedInputDatagram {
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl Deref for EncodedInputDatagram {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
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
    #[error("handshake frame is {0} bytes, limit is {MAX_HANDSHAKE_FRAME_SIZE}")]
    HandshakeTooLarge(usize),
    #[error("device name is {0} bytes, limit is {MAX_DEVICE_NAME_BYTES}")]
    DeviceNameTooLong(usize),
    #[error("unexpected message before connection approval")]
    UnexpectedHandshakeMessage,
    #[error("datagram is {0} bytes, limit is {MAX_DATAGRAM_SIZE}")]
    DatagramTooLarge(usize),
    #[error("datagram is {actual} bytes, expected {expected}")]
    InvalidDatagramLength { actual: usize, expected: usize },
    #[error("unknown input event tag: {0}")]
    UnknownInputEventTag(u8),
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

pub fn encode_datagram(datagram: &InputDatagram) -> Result<EncodedInputDatagram, ProtocolError> {
    datagram.validate()?;
    let mut bytes = [0_u8; MAX_DATAGRAM_SIZE];
    let mut offset = 0;
    write_bytes(&mut bytes, &mut offset, datagram.magic);
    write_bytes(&mut bytes, &mut offset, datagram.version.to_be_bytes());
    write_bytes(&mut bytes, &mut offset, datagram.session_id.to_be_bytes());
    write_bytes(&mut bytes, &mut offset, datagram.transfer_id.to_be_bytes());
    write_bytes(&mut bytes, &mut offset, datagram.sequence.to_be_bytes());

    match datagram.event {
        InputEvent::Pointer(PointerEvent::Motion { time, dx, dy }) => {
            write_bytes(&mut bytes, &mut offset, [MOTION_TAG]);
            write_bytes(&mut bytes, &mut offset, time.to_be_bytes());
            write_bytes(&mut bytes, &mut offset, dx.to_be_bytes());
            write_bytes(&mut bytes, &mut offset, dy.to_be_bytes());
        }
        InputEvent::Pointer(PointerEvent::Button {
            time,
            button,
            state,
        }) => {
            write_bytes(&mut bytes, &mut offset, [BUTTON_TAG]);
            write_bytes(&mut bytes, &mut offset, time.to_be_bytes());
            write_bytes(&mut bytes, &mut offset, button.to_be_bytes());
            write_bytes(&mut bytes, &mut offset, state.to_be_bytes());
        }
        InputEvent::Pointer(PointerEvent::Axis { time, axis, value }) => {
            write_bytes(&mut bytes, &mut offset, [AXIS_TAG]);
            write_bytes(&mut bytes, &mut offset, time.to_be_bytes());
            write_bytes(&mut bytes, &mut offset, [axis]);
            write_bytes(&mut bytes, &mut offset, value.to_be_bytes());
        }
        InputEvent::Pointer(PointerEvent::AxisDiscrete120 { axis, value }) => {
            write_bytes(&mut bytes, &mut offset, [AXIS_DISCRETE_120_TAG]);
            write_bytes(&mut bytes, &mut offset, [axis]);
            write_bytes(&mut bytes, &mut offset, value.to_be_bytes());
        }
        InputEvent::Keyboard(KeyboardEvent::Key { time, key, state }) => {
            write_bytes(&mut bytes, &mut offset, [KEY_TAG]);
            write_bytes(&mut bytes, &mut offset, time.to_be_bytes());
            write_bytes(&mut bytes, &mut offset, key.to_be_bytes());
            write_bytes(&mut bytes, &mut offset, [state]);
        }
        InputEvent::Keyboard(KeyboardEvent::Modifiers {
            depressed,
            latched,
            locked,
            group,
        }) => {
            write_bytes(&mut bytes, &mut offset, [MODIFIERS_TAG]);
            write_bytes(&mut bytes, &mut offset, depressed.to_be_bytes());
            write_bytes(&mut bytes, &mut offset, latched.to_be_bytes());
            write_bytes(&mut bytes, &mut offset, locked.to_be_bytes());
            write_bytes(&mut bytes, &mut offset, group.to_be_bytes());
        }
    }

    Ok(EncodedInputDatagram {
        bytes,
        len: offset as u8,
    })
}

pub fn decode_datagram(payload: &[u8]) -> Result<InputDatagram, ProtocolError> {
    if payload.len() > MAX_DATAGRAM_SIZE {
        return Err(ProtocolError::DatagramTooLarge(payload.len()));
    }
    if payload.len() < DATAGRAM_HEADER_SIZE + 1 {
        return Err(ProtocolError::InvalidDatagramLength {
            actual: payload.len(),
            expected: DATAGRAM_HEADER_SIZE + 1,
        });
    }

    let tag = payload[DATAGRAM_EVENT_OFFSET];
    let expected = datagram_size(tag)?;
    if payload.len() != expected {
        return Err(ProtocolError::InvalidDatagramLength {
            actual: payload.len(),
            expected,
        });
    }

    let mut offset = 0;
    let magic = read_bytes(payload, &mut offset);
    let version = u16::from_be_bytes(read_bytes(payload, &mut offset));
    let session_id = u64::from_be_bytes(read_bytes(payload, &mut offset));
    let transfer_id = u64::from_be_bytes(read_bytes(payload, &mut offset));
    let sequence = u64::from_be_bytes(read_bytes(payload, &mut offset));
    offset += 1;

    let event = match tag {
        MOTION_TAG => InputEvent::Pointer(PointerEvent::Motion {
            time: u32::from_be_bytes(read_bytes(payload, &mut offset)),
            dx: f64::from_be_bytes(read_bytes(payload, &mut offset)),
            dy: f64::from_be_bytes(read_bytes(payload, &mut offset)),
        }),
        BUTTON_TAG => InputEvent::Pointer(PointerEvent::Button {
            time: u32::from_be_bytes(read_bytes(payload, &mut offset)),
            button: u32::from_be_bytes(read_bytes(payload, &mut offset)),
            state: u32::from_be_bytes(read_bytes(payload, &mut offset)),
        }),
        AXIS_TAG => {
            let time = u32::from_be_bytes(read_bytes(payload, &mut offset));
            let axis = read_bytes::<1>(payload, &mut offset)[0];
            let value = f64::from_be_bytes(read_bytes(payload, &mut offset));
            InputEvent::Pointer(PointerEvent::Axis { time, axis, value })
        }
        AXIS_DISCRETE_120_TAG => InputEvent::Pointer(PointerEvent::AxisDiscrete120 {
            axis: read_bytes::<1>(payload, &mut offset)[0],
            value: i32::from_be_bytes(read_bytes(payload, &mut offset)),
        }),
        KEY_TAG => InputEvent::Keyboard(KeyboardEvent::Key {
            time: u32::from_be_bytes(read_bytes(payload, &mut offset)),
            key: u32::from_be_bytes(read_bytes(payload, &mut offset)),
            state: read_bytes::<1>(payload, &mut offset)[0],
        }),
        MODIFIERS_TAG => InputEvent::Keyboard(KeyboardEvent::Modifiers {
            depressed: u32::from_be_bytes(read_bytes(payload, &mut offset)),
            latched: u32::from_be_bytes(read_bytes(payload, &mut offset)),
            locked: u32::from_be_bytes(read_bytes(payload, &mut offset)),
            group: u32::from_be_bytes(read_bytes(payload, &mut offset)),
        }),
        _ => return Err(ProtocolError::UnknownInputEventTag(tag)),
    };

    let datagram = InputDatagram {
        magic,
        version,
        session_id,
        transfer_id,
        sequence,
        event,
    };
    datagram.validate()?;
    Ok(datagram)
}

fn datagram_size(tag: u8) -> Result<usize, ProtocolError> {
    match tag {
        MOTION_TAG => Ok(MOTION_DATAGRAM_SIZE),
        BUTTON_TAG => Ok(BUTTON_DATAGRAM_SIZE),
        AXIS_TAG => Ok(AXIS_DATAGRAM_SIZE),
        AXIS_DISCRETE_120_TAG => Ok(AXIS_DISCRETE_120_DATAGRAM_SIZE),
        KEY_TAG => Ok(KEY_DATAGRAM_SIZE),
        MODIFIERS_TAG => Ok(MODIFIERS_DATAGRAM_SIZE),
        _ => Err(ProtocolError::UnknownInputEventTag(tag)),
    }
}

fn write_bytes<const N: usize>(
    buffer: &mut [u8; MAX_DATAGRAM_SIZE],
    offset: &mut usize,
    value: [u8; N],
) {
    buffer[*offset..*offset + N].copy_from_slice(&value);
    *offset += N;
}

fn read_bytes<const N: usize>(payload: &[u8], offset: &mut usize) -> [u8; N] {
    let mut value = [0_u8; N];
    value.copy_from_slice(&payload[*offset..*offset + N]);
    *offset += N;
    value
}
