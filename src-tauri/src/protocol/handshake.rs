use bincode::Options;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};

use super::{ProtocolError, WireMessage};

pub const MAX_HANDSHAKE_FRAME_SIZE: usize = 4096;
pub const MAX_DEVICE_NAME_BYTES: usize = 256;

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

pub async fn read_handshake_frame<R>(reader: &mut R) -> Result<Option<WireMessage>, ProtocolError>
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
    let message = bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .allow_trailing_bytes()
        .with_limit(MAX_HANDSHAKE_FRAME_SIZE as u64)
        .deserialize(&payload)?;
    validate(&message)?;
    Ok(Some(message))
}

pub async fn write_handshake_frame<W>(
    writer: &mut W,
    message: &WireMessage,
) -> Result<(), ProtocolError>
where
    W: AsyncWrite + Unpin,
{
    validate(message)?;
    let length = bincode::serialized_size(message)?;
    if length > MAX_HANDSHAKE_FRAME_SIZE as u64 {
        return Err(ProtocolError::HandshakeTooLarge(
            usize::try_from(length).unwrap_or(usize::MAX),
        ));
    }
    super::write_frame(writer, message).await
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
