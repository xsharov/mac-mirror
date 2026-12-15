use std::{cell::RefCell, io, rc::Rc};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{
    model::Edge,
    protocol::{InputEvent, TransferId},
};

const PATTERN: &str = "Noise_NNpsk0_25519_ChaChaPoly_SHA256";
const HANDSHAKE: usize = 48;
const PAYLOAD: usize = 64;
const FRAME: usize = PAYLOAD + 16;

pub(crate) type Key = [u8; 32];

pub(crate) fn pairing_key(code: &str) -> Result<Key, String> {
    let code = code.replace(['-', ' '], "").to_ascii_lowercase();
    if code.len() != 32 || !code.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("Enter the 32 characters shown on your Mac.".into());
    }
    Ok(Sha256::digest(code.as_bytes()).into())
}

#[derive(Deserialize, Serialize, PartialEq)]
pub(super) enum Packet {
    Confirm,
    Ready,
    Unavailable,
    Enter(TransferId, Edge),
    Ack(TransferId),
    Input(TransferId, InputEvent),
    Leave(TransferId),
    Ping(u64),
    Pong(u64),
}

#[derive(Clone)]
pub(super) struct Channel(Rc<RefCell<snow::TransportState>>);

fn invalid(_: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid secure login message")
}

impl Channel {
    pub(super) async fn handshake<S: AsyncRead + AsyncWrite + Unpin>(
        stream: &mut S,
        key: &Key,
        initiator: bool,
    ) -> io::Result<Self> {
        let builder = snow::Builder::new(PATTERN.parse().map_err(invalid)?)
            .prologue(b"Mac Mirror login input v1")
            .map_err(invalid)?
            .psk(0, key)
            .map_err(invalid)?;
        let mut state = if initiator {
            builder.build_initiator()
        } else {
            builder.build_responder()
        }
        .map_err(invalid)?;
        let mut frame = [0; HANDSHAKE];
        for send in [initiator, !initiator] {
            if send {
                if state.write_message(&[], &mut frame).map_err(invalid)? != HANDSHAKE {
                    return Err(invalid("length"));
                }
                stream.write_all(&frame).await?;
            } else {
                stream.read_exact(&mut frame).await?;
                state.read_message(&frame, &mut []).map_err(invalid)?;
            }
        }
        let channel = Self(Rc::new(RefCell::new(
            state.into_transport_mode().map_err(invalid)?,
        )));
        if initiator {
            channel.send(stream, Packet::Confirm).await?;
        } else if channel.read(stream).await? != Packet::Confirm {
            return Err(invalid("confirmation"));
        }
        Ok(channel)
    }

    pub(super) async fn send<W: AsyncWrite + Unpin>(
        &self,
        writer: &mut W,
        packet: Packet,
    ) -> io::Result<()> {
        let mut payload = [0; PAYLOAD];
        bincode::serialize_into(&mut payload[..], &packet).map_err(invalid)?;
        let mut frame = [0; FRAME];
        self.0
            .borrow_mut()
            .write_message(&payload, &mut frame)
            .map_err(invalid)?;
        writer.write_all(&frame).await
    }

    pub(super) async fn read<R: AsyncRead + Unpin>(&self, reader: &mut R) -> io::Result<Packet> {
        let mut frame = [0; FRAME];
        reader.read_exact(&mut frame).await?;
        let mut payload = [0; PAYLOAD];
        self.0
            .borrow_mut()
            .read_message(&frame, &mut payload)
            .map_err(invalid)?;
        bincode::deserialize(&payload).map_err(invalid)
    }
}
