use std::path::Path;

use crate::cli::{DecodeFormat, EncodeFormat, RegisterOrder};
use crate::decode::{apply_byte_swap, decode_rows};
use crate::values::{Encoding, PLAIN_WORDS};

fn encoding(format: EncodeFormat) -> Encoding {
    Encoding {
        format: Some(format),
        order: RegisterOrder::Msrf,
        swap_bytes: false,
    }
}

#[test]
fn encoded_values_match_known_registers() {
    let words = |format, text| encoding(format).registers(text).unwrap();
    assert_eq!(words(EncodeFormat::F32, "1.5"), [0x3FC0, 0x0000]);
    assert_eq!(words(EncodeFormat::I16, "-1"), [0xFFFF]);
    assert_eq!(words(EncodeFormat::U32, "0x12345678"), [0x1234, 0x5678]);
    assert_eq!(words(EncodeFormat::Bin, "0b1010_0101"), [0x00A5]);

    let mut reversed = encoding(EncodeFormat::U32);
    reversed.order = RegisterOrder::Lsrf;
    assert_eq!(reversed.registers("0x12345678").unwrap(), [0x5678, 0x1234]);
    reversed.swap_bytes = true;
    assert_eq!(reversed.registers("0x12345678").unwrap(), [0x7856, 0x3412]);
}

#[test]
fn decode_returns_the_encoded_value_for_every_format_and_order() {
    let cases = [
        (EncodeFormat::Bin, DecodeFormat::Bin, "1000_0000_0000_0001"),
        (EncodeFormat::U16, DecodeFormat::U16, "65535"),
        (EncodeFormat::I16, DecodeFormat::I16, "-32768"),
        (EncodeFormat::U32, DecodeFormat::U32, "4294967295"),
        (EncodeFormat::I32, DecodeFormat::I32, "-2147483648"),
        (EncodeFormat::U64, DecodeFormat::U64, "18446744073709551615"),
        (EncodeFormat::I64, DecodeFormat::I64, "-9223372036854775808"),
        (EncodeFormat::F32, DecodeFormat::F32, "-12.75"),
        (EncodeFormat::F32, DecodeFormat::F32, "NaN"),
        (EncodeFormat::F64, DecodeFormat::F64, "1e300"),
        (EncodeFormat::F64, DecodeFormat::F64, "-inf"),
    ];
    for (format, decode, text) in cases {
        for order in [RegisterOrder::Msrf, RegisterOrder::Lsrf] {
            for swap_bytes in [false, true] {
                let encoding = Encoding {
                    format: Some(format),
                    order,
                    swap_bytes,
                };
                let words = encoding.registers(text).unwrap();
                let (rows, rest) =
                    decode_rows(&apply_byte_swap(&words, swap_bytes), 0, decode, order);
                assert_eq!((rows.len(), rest), (1, 0), "{format:?}");
                assert_eq!(rows[0].value, text, "{format:?} {order:?} {swap_bytes}");
            }
        }
    }
}

#[test]
fn values_outside_the_format_are_rejected() {
    for (format, text) in [
        (EncodeFormat::U16, "65536"),
        (EncodeFormat::U16, "-1"),
        (EncodeFormat::I16, "32768"),
        (EncodeFormat::I32, "1.5"),
        (EncodeFormat::U64, "18446744073709551616"),
        (EncodeFormat::F32, "1e39"),
        (EncodeFormat::F32, "-1e39"),
        (EncodeFormat::F64, "1e309"),
        (EncodeFormat::F64, "abc"),
        (EncodeFormat::Bin, "102"),
        (EncodeFormat::Bin, "1_0000_0000_0000_0000"),
        (EncodeFormat::Bin, ""),
    ] {
        let error = encoding(format).registers(text).unwrap_err();
        assert!(error.contains(&format!("'{text}'")), "{error}");
    }
    assert!(PLAIN_WORDS.registers("65536").is_err());
}

#[test]
fn a_value_file_reports_the_line_of_an_error() {
    let path = Path::new("values.txt");
    let words = PLAIN_WORDS.file_registers("# saved\n1, 0x2\n\n3 4 # rest\r\n", path);
    assert_eq!(words.unwrap(), [1, 2, 3, 4]);
    let error = PLAIN_WORDS.file_registers("1\n2,x\n", path).unwrap_err();
    assert!(error.to_string().contains("values.txt line 2"), "{error}");
    let empty = PLAIN_WORDS.file_registers("# nothing\n", path).unwrap_err();
    assert!(empty.to_string().contains("no values"), "{empty}");
}
