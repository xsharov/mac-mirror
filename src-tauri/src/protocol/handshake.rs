use bincode::Options;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};

use super::{PROTOCOL_VERSION, ProtocolError, WireMessage};

pub const MAX_HANDSHAKE_FRAME_SIZE: usize = 4096;
pub const MAX_DEVICE_NAME_BYTES: usize = 256;
const MEDIA_KEY_CAPABILITY: &[u8] = b"MMMK\x01";
const LOGIN_REQUIRED: &[u8] = b"MMLG\x01";

#[derive(Debug)]
pub struct PeerHandshake {
    pub message: WireMessage,
    pub accepts_media_keys: bool,
    pub awaiting_login: bool,
}

fn supports_capabilities(message: &WireMessage) -> bool {
    matches!(
        message,
        WireMessage::Hello {
            version: PROTOCOL_VERSION,
            ..
        } | WireMessage::Approved { .. }
    )
}

pub fn validate_device_name(name: &str) -> Result<(), ProtocolError> {
    if name.len() > MAX_DEVICE_NAME_BYTES {
        return Err(ProtocolError::DeviceNameTooLong(name.len()));
    }
    Ok(())
}

pub fn handshake_device_name(name: &str) -> String {
    let mut end = name.len().min(MAX_DEVICE_NAME_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name[..end].to_owned()
}

#[cfg(test)]
pub async fn read_handshake_frame<R>(reader: &mut R) -> Result<Option<WireMessage>, ProtocolError>
where
    R: AsyncRead + Unpin,
{
    Ok(read_peer_handshake(reader)
        .await?
        .map(|frame| frame.message))
}

pub async fn read_peer_handshake<R>(reader: &mut R) -> Result<Option<PeerHandshake>, ProtocolError>
where
    R: AsyncRead + Unpin,
{
    let mut length = [0_u8; 4];
    if reader.read(&mut length[..1]).await? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut length[1..]).await?;
    let length = u32::from_be_bytes(length) as usize;
    if length > MAX_HANDSHAKE_FRAME_SIZE {
        return Err(ProtocolError::HandshakeTooLarge(length));
    }
    let mut payload = vec![0_u8; length];
    reader.read_exact(&mut payload).await?;
    let mut remaining = payload.as_slice();
    let message = bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .allow_trailing_bytes()
        .with_limit(MAX_HANDSHAKE_FRAME_SIZE as u64)
        .deserialize_from(&mut remaining)?;
    validate(&message)?;
    let accepts_media_keys = supports_capabilities(&message) && remaining == MEDIA_KEY_CAPABILITY;
    let awaiting_login =
        matches!(message, WireMessage::AwaitingApproval) && remaining == LOGIN_REQUIRED;
    Ok(Some(PeerHandshake {
        message,
        accepts_media_keys,
        awaiting_login,
    }))
}

#[cfg(any(target_os = "macos", test))]
pub async fn write_awaiting_login<W: AsyncWrite + Unpin>(
    writer: &mut W,
) -> Result<(), ProtocolError> {
    let mut payload = super::encode_wire_payload(&WireMessage::AwaitingApproval)?;
    payload.extend_from_slice(LOGIN_REQUIRED);
    super::write_payload(writer, &payload).await
}

pub async fn write_handshake_frame<W>(
    writer: &mut W,
    message: &WireMessage,
) -> Result<(), ProtocolError>
where
    W: AsyncWrite + Unpin,
{
    write_handshake(writer, message, cfg!(target_os = "macos")).await
}

async fn write_handshake<W>(
    writer: &mut W,
    message: &WireMessage,
    accepts_media_keys: bool,
) -> Result<(), ProtocolError>
where
    W: AsyncWrite + Unpin,
{
    validate(message)?;
    let trailer = if accepts_media_keys && supports_capabilities(message) {
        MEDIA_KEY_CAPABILITY
    } else {
        &[]
    };
    let length = bincode::serialized_size(message)?.saturating_add(trailer.len() as u64);
    if length > MAX_HANDSHAKE_FRAME_SIZE as u64 {
        return Err(ProtocolError::HandshakeTooLarge(
            usize::try_from(length).unwrap_or(usize::MAX),
        ));
    }
    let mut payload = super::encode_wire_payload(message)?;
    payload.extend_from_slice(trailer);
    super::write_payload(writer, &payload).await
}

fn validate(message: &WireMessage) -> Result<(), ProtocolError> {
    match message {
        WireMessage::Hello { device_name, .. } | WireMessage::Approved { device_name, .. } => {
            validate_device_name(device_name)?;
        }
        WireMessage::AwaitingApproval
        | WireMessage::Rejected { .. }
        | WireMessage::TransferHello { .. } => {}
        _ => return Err(ProtocolError::UnexpectedHandshakeMessage),
    }
    Ok(())
}

#[cfg(test)]
mod tests;
