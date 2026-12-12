use audio_mirror_wire::*;

#[test]
fn stereo_packet_preserves_sample_order_and_big_endian_fields() {
    let header = PacketHeader {
        sequence: u16::MAX,
        timestamp: 0x01020304,
        ssrc: 0x05060708,
    };
    let mut frames = [[0; CHANNELS]; FRAMES_PER_PACKET];
    frames[0] = [i16::MIN, i16::MAX];
    frames[FRAMES_PER_PACKET - 1] = [1, -1];
    let mut packet = [0; PACKET_BYTES];
    encode_packet(header, &frames, &mut packet).unwrap();
    assert_eq!(
        &packet[..16],
        &[128, 96, 255, 255, 1, 2, 3, 4, 5, 6, 7, 8, 128, 0, 127, 255]
    );
    assert_eq!(
        decode_packet(&packet).unwrap(),
        DecodedPacket { header, frames }
    );
}

#[test]
fn audio_requires_a_complete_supported_packet_and_a_stream_identity() {
    let mut packet = [0; PACKET_BYTES];
    assert!(matches!(
        decode_packet(&packet[..PACKET_BYTES - 1]),
        Err(PacketError::WrongLength { .. })
    ));
    assert_eq!(decode_packet(&packet), Err(PacketError::UnsupportedHeader));
    packet[0] = RTP_VERSION << 6;
    assert_eq!(
        decode_packet(&packet),
        Err(PacketError::WrongPayloadType(0))
    );
    packet[1] = PAYLOAD_TYPE;
    assert_eq!(decode_packet(&packet), Err(PacketError::ZeroSsrc));
}

#[test]
fn media_commands_use_distinct_codes_and_reject_unknown_messages() {
    for (code, command) in [
        (1, MediaCommand::Previous),
        (2, MediaCommand::PlayPause),
        (3, MediaCommand::Next),
    ] {
        let packet = encode_media_command(command);
        assert_eq!(packet[5], code);
        assert_eq!(decode_media_command(&packet), Ok(command));
        assert!(decode_media_command(&packet[..5]).is_err());
    }
    let mut packet = encode_media_command(MediaCommand::Next);
    packet[5] = 4;
    assert_eq!(
        decode_media_command(&packet),
        Err(MediaCommandError::UnknownCommand(4))
    );
    packet[4] = 2;
    assert_eq!(
        decode_media_command(&packet),
        Err(MediaCommandError::UnsupportedVersion(2))
    );
    packet[0] = 0;
    assert_eq!(
        decode_media_command(&packet),
        Err(MediaCommandError::WrongMagic)
    );
}
