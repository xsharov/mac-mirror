use super::*;
use crate::{
    file_transfer::TransferBinding,
    model::DeviceId,
    protocol::{ClipboardPayload, InputDatagram, InputEvent, KeyboardEvent},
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
        write_handshake_frame(&mut restricted, &message)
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
