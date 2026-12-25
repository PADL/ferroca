//! The encodings that AES70-3 gives examples of, and what must be refused.

use ferroca::types::*;
use ferroca::wire::{Command, *};
use std::collections::BTreeMap;
use std::time::Duration;

#[track_caller]
fn round_trip<T: Encode + Decode + PartialEq + std::fmt::Debug>(value: T, bytes: &[u8]) {
    assert_eq!(value.to_bytes().unwrap(), bytes);
    assert_eq!(T::from_bytes(bytes).unwrap(), value);
}

#[test]
fn a_counter_is_encoded_as_in_clause_6_3_2_4() {
    let counter = Counter {
        id: 3,
        value: 100,
        initial_value: 0,
        role: "Errors".into(),
        notifiers: vec![],
    };
    let mut bytes = vec![0, 3, 0, 0, 0, 0, 0, 0, 0, 100, 0, 0, 0, 0, 0, 0, 0, 0, 0, 6];
    bytes.extend(b"Errors\0\0");
    round_trip(counter, &bytes);
}

#[test]
fn a_gain_notification_is_encoded_as_in_clause_6_2_4_8() {
    let event = Event {
        emitter_ono: 10001,
        event_id: EventID::new(1, 1),
    };
    let data = (
        PropertyID::new(4, 1),
        -22.0f32,
        PropertyChangeType::CurrentChanged,
    )
        .to_bytes()
        .unwrap();
    let message = encode_notification2(event, NotificationType::Event, &data).unwrap();
    assert_eq!(
        encode_pdu(Outgoing::Notification2, &[message]).unwrap(),
        [
            0x3b, 0, 1, 0, 0, 0, 0x1f, 5, 0, 1, 0, 0, 0, 0x16, 0, 0, 0x27, 0x11, 0, 1, 0, 1, 0, 0,
            4, 0, 1, 0xc1, 0xb0, 0, 0, 1
        ]
    );
}

#[test]
fn a_string_counts_code_points() {
    round_trip(
        "✨Unicode✨".to_string(),
        b"\0\x09\xe2\x9c\xa8Unicode\xe2\x9c\xa8",
    );
    round_trip("🍎".to_string(), b"\0\x01\xf0\x9f\x8d\x8e");
    round_trip(String::new(), &[0, 0]);
    // cut short, a stray continuation, and a surrogate
    for bad in [
        &b"\0\x02a"[..],
        b"\0\x01\x80",
        b"\0\x01\xed\xa0\x80",
        b"\0\x01\xe2\x9c",
    ] {
        assert!(String::from_bytes(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn containers() {
    round_trip(
        BTreeMap::from([("A".to_string(), 1u16), ("B".into(), 2)]),
        b"\0\x02\0\x01A\0\x01\0\x01B\0\x02",
    );
    round_trip(
        vec![(
            1u16,
            PortID {
                direction: IODirection::Output,
                index: 2,
            },
        )],
        &[0, 1, 0, 1, 2, 0, 2],
    );
    round_trip(ClassID::new(&[1, 1, 1, 5]), &[0, 4, 0, 1, 0, 1, 0, 1, 0, 5]);
    round_trip(LongBlob(vec![7]), &[0, 0, 0, 1, 7]);
    round_trip([1u8, 2, 3], &[1, 2, 3]);
    round_trip(Variant::<u32, bool>::Second(true), &[0, 1, 1]);
    assert_eq!(
        BTreeMap::<u8, u8>::from_bytes(&[0, 2, 1, 1, 1, 2]),
        Err(WireError::Invalid)
    );
    assert_eq!(
        Vec::<u64>::from_bytes(&[0xff, 0xff]),
        Err(WireError::Truncated)
    );
    assert_eq!(vec![0u8; 65536].to_bytes(), Err(WireError::TooLong));
}

#[test]
fn a_bitstring_starts_at_the_top_of_its_first_byte() {
    let mut bits = Bitstring::new(9);
    assert!(bits.set(0, true) && bits.set(8, true) && !bits.set(9, true));
    assert_eq!(
        (bits.get(0), bits.get(1), bits.get(9)),
        (Some(true), Some(false), None)
    );
    round_trip(bits, &[0, 9, 0x80, 0x80]);
}

#[test]
fn a_grid_is_its_dimensions_and_then_its_rows() {
    let grid = Array2D::new(3, 2, vec![1u8, 2, 3, 4, 5, 6]).unwrap();
    assert_eq!((grid.get(2, 0), grid.get(0, 1)), (Some(&3), Some(&4)));
    assert_eq!((grid.get(3, 0), grid.get(0, 2)), (None, None));
    round_trip(grid, &[0, 3, 0, 2, 1, 2, 3, 4, 5, 6]);
    assert_eq!(Array2D::new(3, 2, vec![1u8]), None);
    assert_eq!(
        Array2D::<u8>::from_bytes(&[0xff, 0xff, 0xff, 0xff, 1]),
        Err(WireError::Truncated)
    );
}

#[test]
fn a_long_list_has_a_32_bit_count() {
    round_trip(List32(vec![7u16, 8]), &[0, 0, 0, 2, 0, 7, 0, 8]);
    assert_eq!(
        List32::<u16>::from_bytes(&[0xff, 0xff, 0xff, 0xff, 0]),
        Err(WireError::Truncated)
    );
}

#[test]
fn an_enumeration_refuses_values_it_does_not_have() {
    assert_eq!(MuteState::from_bytes(&[3]), Err(WireError::Invalid));
    assert_eq!(
        TimeDeliveryMechanism::from_bytes(&[127]),
        Err(WireError::Invalid)
    );
    round_trip(TimeDeliveryMechanism::Vendor(200), &[200]);
    round_trip(TimeDeliveryMechanism::GPS, &[12]);
}

#[test]
fn a_command() {
    let parameters = Parameters {
        count: 1,
        data: &[1, 0, 2],
    };
    let command = Command {
        handle: 100,
        target: 5000,
        method: MethodID::new(2, 6),
        parameters,
    };
    let pdu = command.to_pdu(true).unwrap();
    assert_eq!(pdu[..10], [0x3b, 0, 1, 0, 0, 0, 29, 1, 0, 1]);
    assert_eq!(
        pdu[10..],
        [
            0, 0, 0, 20, 0, 0, 0, 100, 0, 0, 19, 136, 0, 2, 0, 6, 1, 1, 0, 2
        ]
    );
    assert_eq!(
        Incoming::decode(&pdu),
        Ok(Incoming::Commands {
            commands: vec![command],
            response_required: true
        })
    );
    // no part of it is taken for the whole
    for len in 0..pdu.len() {
        assert!(Incoming::decode(&pdu[..len]).is_err());
    }
}

#[test]
fn keep_alives_are_in_seconds_or_milliseconds() {
    for (heartbeat, len) in [
        (Duration::from_secs(1), 12),
        (Duration::from_millis(1500), 14),
    ] {
        let pdu = encode_keep_alive(heartbeat).unwrap();
        assert_eq!(pdu.len(), len);
        assert_eq!(Incoming::decode(&pdu), Ok(Incoming::KeepAlive(heartbeat)));
    }
    assert_eq!(
        encode_keep_alive(Duration::from_secs(1)).unwrap(),
        [0x3b, 0, 1, 0, 0, 0, 11, 4, 0, 1, 0, 1]
    );
}

#[test]
fn malformed_pdus_are_refused() {
    let good = encode_keep_alive(Duration::from_secs(1)).unwrap();
    let with = |index: usize, value: u8| {
        let mut bad = good.clone();
        bad[index] = value;
        bad
    };
    assert_eq!(pdu_len(&with(0, 0x3c)), Err(WireError::Invalid));
    assert_eq!(pdu_len(&with(2, 0)), Err(WireError::Invalid)); // version 0
    assert_eq!(pdu_len(&with(6, 8)), Err(WireError::Invalid)); // shorter than its header
    assert_eq!(pdu_len(&good[..9]), Ok(None));
    assert!(Incoming::decode(&with(7, 9)).is_err()); // no such type
    // a message that says it is shorter than its own size field, or longer than the PDU
    let command = Command {
        handle: 1,
        target: 1,
        method: MethodID::new(1, 1),
        parameters: Parameters::default(),
    };
    for size in [0, 3, 200] {
        let mut pdu = command.to_pdu(true).unwrap();
        pdu[13] = size;
        assert!(Incoming::decode(&pdu).is_err());
    }
}

/// Every byte of a command changed to every value: it may be refused, but not panic.
#[test]
fn no_single_byte_breaks_the_decoder() {
    let parameters = Parameters {
        count: 1,
        data: &[0, 3, 65, 66, 67],
    };
    let pdu = Command {
        handle: 1,
        target: 100,
        method: MethodID::new(3, 17),
        parameters,
    }
    .to_pdu(true)
    .unwrap();
    for index in 0..pdu.len() {
        for value in 0..=255 {
            let mut changed = pdu.clone();
            changed[index] = value;
            if let Ok(Incoming::Commands { commands, .. }) = Incoming::decode(&changed) {
                for command in commands {
                    let _ = String::from_bytes(command.parameters.data);
                    let _ = MediaStreamEndpoint::from_bytes(command.parameters.data);
                }
            }
        }
    }
}
