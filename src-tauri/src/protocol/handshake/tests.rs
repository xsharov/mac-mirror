use super::*;
use crate::{
    file_transfer::TransferBinding,
    model::DeviceId,
    protocol::{ClipboardPayload, InputDatagram, InputEvent, KeyboardEvent, PlaybackKey},
};

async fn encoded(message: &WireMessage) -> Vec<u8> {
    let mut bytes = Vec::new();
    crate::protocol::write_frame(&mut bytes, message)
        .await
        .unwrap();
    bytes
}

#[tokio::test]
async fn legacy_long_names_still_connect_with_a_bounded_utf8_display_name() {
    for saved_name in [
        "x".repeat(257),
        "😀".repeat(65),
        format!("{}😀", "x".repeat(255)),
    ] {
        assert!(validate_device_name(&saved_name).is_err());
        let advertised = handshake_device_name(&saved_name);
        assert!(saved_name.starts_with(&advertised));
        assert!(advertised.len() <= MAX_DEVICE_NAME_BYTES);
        assert!(validate_device_name(&advertised).is_ok());
        for message in [
            WireMessage::hello(DeviceId::new(), advertised.clone(), 4242),
            WireMessage::Approved {
                session_id: 7,
                device_id: DeviceId::new(),
                device_name: advertised.clone(),
                udp_port: 4242,
            },
        ] {
            let mut bytes = Vec::new();
            write_handshake_frame(&mut bytes, &message).await.unwrap();
            assert_eq!(
                read_handshake_frame(&mut &bytes[..]).await.unwrap(),
                Some(message)
            );
        }
    }
    assert_eq!(handshake_device_name("MacBook"), "MacBook");
}

#[tokio::test]
async fn oversized_prefix_fails_without_reading_a_body() {
    for length in [
        MAX_HANDSHAKE_FRAME_SIZE + 1,
        crate::protocol::MAX_FRAME_SIZE,
    ] {
        let bytes = (length as u32).to_be_bytes();
        assert!(matches!(
            read_handshake_frame(&mut &bytes[..]).await,
            Err(ProtocolError::HandshakeTooLarge(actual)) if actual == length
        ));
    }
}

#[tokio::test]
async fn valid_handshakes_keep_the_existing_wire_format() {
    let device_id = DeviceId::new();
    let messages = [
        WireMessage::hello(device_id, "я".repeat(MAX_DEVICE_NAME_BYTES / 2), 4242),
        WireMessage::AwaitingApproval,
        WireMessage::Approved {
            session_id: 7,
            device_id,
            device_name: "Mac".to_owned(),
            udp_port: 4242,
        },
        WireMessage::Rejected {
            reason: "rejected by user".to_owned(),
        },
        WireMessage::TransferHello {
            binding: TransferBinding::random(7),
        },
    ];
    for message in messages {
        let bytes = encoded(&message).await;
        assert_eq!(
            read_handshake_frame(&mut &bytes[..]).await.unwrap(),
            Some(message.clone())
        );
        let mut restricted = Vec::new();
        write_handshake(&mut restricted, &message, false)
            .await
            .unwrap();
        assert_eq!(restricted, bytes);
        assert_eq!(
            crate::protocol::read_frame(&mut &restricted[..])
                .await
                .unwrap(),
            Some(message)
        );
    }
}

#[tokio::test]
async fn media_capability_is_optional_and_legacy_handshake_readers_can_ignore_it() {
    let id = DeviceId::new();
    for message in [
        WireMessage::hello(id, "Mac", 4242),
        WireMessage::Approved {
            session_id: 7,
            device_id: id,
            device_name: "Mac".into(),
            udp_port: 4242,
        },
    ] {
        let legacy = encoded(&message).await;
        let peer = read_peer_handshake(&mut &legacy[..])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peer.message, message);
        assert!(!peer.accepts_media_keys);

        let mut extended = Vec::new();
        write_handshake(&mut extended, &message, true)
            .await
            .unwrap();
        let length = u32::from_be_bytes(extended[..4].try_into().unwrap()) as usize;
        assert_eq!(length, extended.len() - 4);
        assert_eq!(&extended[4..legacy.len()], &legacy[4..]);
        assert_eq!(&extended[legacy.len()..], MEDIA_KEY_CAPABILITY);
        let old_reader: WireMessage = bincode::DefaultOptions::new()
            .with_fixint_encoding()
            .allow_trailing_bytes()
            .with_limit(MAX_HANDSHAKE_FRAME_SIZE as u64)
            .deserialize(&extended[4..])
            .unwrap();
        assert_eq!(old_reader, message);
        let peer = read_peer_handshake(&mut &extended[..])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peer.message, message);
        assert!(peer.accepts_media_keys);
        assert!(
            crate::protocol::read_frame(&mut &extended[..])
                .await
                .is_err()
        );

        let mut native = Vec::new();
        write_handshake_frame(&mut native, &message).await.unwrap();
        assert_eq!(
            native,
            if cfg!(target_os = "macos") {
                extended
            } else {
                legacy
            }
        );
    }
}

#[tokio::test]
async fn media_capability_requires_a_complete_marker_on_a_peer_handshake() {
    let id = DeviceId::new();
    let hello = WireMessage::hello(id, "Mac", 4242);
    for trailer in [&b"MMMK"[..], b"MMMK\x02", b"MMMK\x01extra", b"other"] {
        let mut payload = bincode::serialize(&hello).unwrap();
        payload.extend_from_slice(trailer);
        let mut bytes = Vec::new();
        crate::protocol::write_payload(&mut bytes, &payload)
            .await
            .unwrap();
        let peer = read_peer_handshake(&mut &bytes[..]).await.unwrap().unwrap();
        assert_eq!(peer.message, hello);
        assert!(!peer.accepts_media_keys);
    }
    for message in [
        WireMessage::AwaitingApproval,
        WireMessage::Rejected {
            reason: "No".into(),
        },
        WireMessage::TransferHello {
            binding: TransferBinding::random(42),
        },
        WireMessage::Hello {
            version: PROTOCOL_VERSION - 1,
            device_id: id,
            device_name: "Mac".into(),
            udp_port: 4242,
        },
    ] {
        let mut bytes = Vec::new();
        write_handshake(&mut bytes, &message, true).await.unwrap();
        assert_eq!(bytes, encoded(&message).await);
        let mut payload = bincode::serialize(&message).unwrap();
        payload.extend_from_slice(MEDIA_KEY_CAPABILITY);
        bytes.clear();
        crate::protocol::write_payload(&mut bytes, &payload)
            .await
            .unwrap();
        assert!(
            !read_peer_handshake(&mut &bytes[..])
                .await
                .unwrap()
                .unwrap()
                .accepts_media_keys
        );
    }
}

#[tokio::test]
async fn playback_keys_require_an_established_connection_and_keep_existing_wire_tags() {
    let pong = encoded(&WireMessage::Pong { nonce: 1 }).await;
    assert_eq!(&pong[4..8], &16_u32.to_le_bytes());
    for command in [
        PlaybackKey::Previous,
        PlaybackKey::PlayPause,
        PlaybackKey::Next,
        PlaybackKey::Stop,
    ] {
        let message = WireMessage::MediaKey {
            session_id: 32,
            command,
        };
        let bytes = encoded(&message).await;
        assert_eq!(&bytes[4..8], &17_u32.to_le_bytes());
        assert_eq!(
            crate::protocol::read_frame(&mut &bytes[..]).await.unwrap(),
            Some(message.clone())
        );
        assert!(matches!(
            read_peer_handshake(&mut &bytes[..]).await,
            Err(ProtocolError::UnexpectedHandshakeMessage)
        ));
        assert!(
            write_handshake_frame(&mut Vec::new(), &message)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn long_names_unexpected_messages_and_malformed_frames_are_rejected() {
    let name = "x".repeat(MAX_DEVICE_NAME_BYTES + 1);
    for message in [
        WireMessage::hello(DeviceId::new(), name.clone(), 4242),
        WireMessage::Approved {
            session_id: 1,
            device_id: DeviceId::new(),
            device_name: name,
            udp_port: 4242,
        },
    ] {
        let bytes = encoded(&message).await;
        assert!(matches!(
            read_handshake_frame(&mut &bytes[..]).await,
            Err(ProtocolError::DeviceNameTooLong(_))
        ));
        let mut output = Vec::new();
        assert!(write_handshake_frame(&mut output, &message).await.is_err());
        assert!(output.is_empty());
    }
    let bytes = encoded(&WireMessage::Ping { nonce: 1 }).await;
    assert!(matches!(
        read_handshake_frame(&mut &bytes[..]).await,
        Err(ProtocolError::UnexpectedHandshakeMessage)
    ));
    assert!(read_handshake_frame(&mut &[][..]).await.unwrap().is_none());
    for bytes in [
        vec![0],
        vec![0, 0, 0, 2, 0],
        vec![0, 0, 0, 4, 255, 255, 255, 255],
    ] {
        assert!(read_handshake_frame(&mut &bytes[..]).await.is_err());
    }
}

#[tokio::test]
async fn established_clipboard_and_keyboard_paths_keep_their_capabilities() {
    let clipboard = WireMessage::Clipboard {
        session_id: 1,
        sequence: 2,
        payload: ClipboardPayload::Text("x".repeat(MAX_HANDSHAKE_FRAME_SIZE * 2)),
    };
    let bytes = encoded(&clipboard).await;
    assert_eq!(
        crate::protocol::read_frame(&mut &bytes[..]).await.unwrap(),
        Some(clipboard)
    );
    let event = InputEvent::Keyboard(KeyboardEvent::Key {
        time: 1,
        key: 30,
        state: 1,
    });
    let input = WireMessage::Input {
        session_id: 1,
        transfer_id: 2,
        sequence: 3,
        event,
    };
    let bytes = encoded(&input).await;
    assert_eq!(
        crate::protocol::read_frame(&mut &bytes[..]).await.unwrap(),
        Some(input)
    );
    let datagram = InputDatagram::new(1, 2, 3, event);
    let bytes = crate::protocol::encode_datagram(&datagram).unwrap();
    assert_eq!(
        crate::protocol::decode_datagram(bytes.as_ref()).unwrap(),
        datagram
    );
}
