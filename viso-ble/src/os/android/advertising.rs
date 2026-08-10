//! Parsing raw BLE advertising data (AD structures) into a [`ScanResult`].
//!
//! Android delivers the advertisement as the raw bytes from
//! `ScanRecord.getBytes()`. The other backends get these fields pre-parsed by the
//! OS, so this parser lives only in the Android backend. The format is a sequence
//! of length-prefixed AD structures: `[len][type][len-1 bytes of data]…`, as
//! defined by the Bluetooth Core Supplement.

use uuid::Uuid;

use crate::ScanResult;

// AD types we care about (Bluetooth "Assigned Numbers", Generic Access Profile).
const FLAGS: u8 = 0x01;
const INCOMPLETE_16BIT_UUIDS: u8 = 0x02;
const COMPLETE_16BIT_UUIDS: u8 = 0x03;
const INCOMPLETE_32BIT_UUIDS: u8 = 0x04;
const COMPLETE_32BIT_UUIDS: u8 = 0x05;
const INCOMPLETE_128BIT_UUIDS: u8 = 0x06;
const COMPLETE_128BIT_UUIDS: u8 = 0x07;
const TX_POWER_LEVEL: u8 = 0x0A;
const SERVICE_DATA_16BIT: u8 = 0x16;
const SERVICE_DATA_32BIT: u8 = 0x20;
const SERVICE_DATA_128BIT: u8 = 0x21;
const MANUFACTURER_SPECIFIC: u8 = 0xFF;

/// Builds a full 128-bit UUID from a 16-bit assigned number.
fn uuid16(short: u16) -> Uuid {
    crate::uuid16(short)
}

/// Builds a full 128-bit UUID from a 32-bit assigned number.
fn uuid32(short: u32) -> Uuid {
    Uuid::from_fields(
        short,
        0x0000,
        0x1000,
        &[0x80, 0x00, 0x00, 0x80, 0x5F, 0x9B, 0x34, 0xFB],
    )
}

/// A 128-bit UUID from advertising bytes, which are little-endian.
fn uuid128_le(bytes: &[u8; 16]) -> Uuid {
    let mut be = *bytes;
    be.reverse();
    Uuid::from_bytes(be)
}

/// Parses the raw advertising `record` and fills the relevant fields of `out`.
///
/// `out.device_id`, `rssi`, `connectable`, and the names are set by the caller;
/// this fills in service UUIDs, manufacturer/service data, and tx power.
pub(super) fn parse_into(record: &[u8], out: &mut ScanResult) {
    let mut i = 0;
    while i < record.len() {
        let len = record[i] as usize;
        // A zero length marks the end of significant data (padding follows).
        if len == 0 {
            break;
        }
        // `len` counts the type byte plus the payload; guard against truncation.
        if i + 1 + len > record.len() {
            break;
        }
        let ad_type = record[i + 1];
        let data = &record[i + 2..i + 1 + len];
        parse_structure(ad_type, data, out);
        i += 1 + len;
    }
}

fn parse_structure(ad_type: u8, data: &[u8], out: &mut ScanResult) {
    match ad_type {
        FLAGS => {}
        INCOMPLETE_16BIT_UUIDS | COMPLETE_16BIT_UUIDS => {
            for chunk in data.as_chunks::<2>().0 {
                let short = u16::from_le_bytes([chunk[0], chunk[1]]);
                out.service_uuids.push(uuid16(short));
            }
        }
        INCOMPLETE_32BIT_UUIDS | COMPLETE_32BIT_UUIDS => {
            for chunk in data.as_chunks::<4>().0 {
                let short = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                out.service_uuids.push(uuid32(short));
            }
        }
        INCOMPLETE_128BIT_UUIDS | COMPLETE_128BIT_UUIDS => {
            for chunk in data.as_chunks::<16>().0 {
                let mut bytes = [0u8; 16];
                bytes.copy_from_slice(chunk);
                out.service_uuids.push(uuid128_le(&bytes));
            }
        }
        TX_POWER_LEVEL => {
            if let Some(&level) = data.first() {
                out.tx_power = Some(level as i8 as i16);
            }
        }
        SERVICE_DATA_16BIT => {
            if data.len() >= 2 {
                let short = u16::from_le_bytes([data[0], data[1]]);
                out.service_data.insert(uuid16(short), data[2..].to_vec());
            }
        }
        SERVICE_DATA_32BIT => {
            if data.len() >= 4 {
                let short = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
                out.service_data.insert(uuid32(short), data[4..].to_vec());
            }
        }
        SERVICE_DATA_128BIT => {
            if data.len() >= 16 {
                let mut bytes = [0u8; 16];
                bytes.copy_from_slice(&data[..16]);
                out.service_data
                    .insert(uuid128_le(&bytes), data[16..].to_vec());
            }
        }
        MANUFACTURER_SPECIFIC if data.len() >= 2 => {
            let company = u16::from_le_bytes([data[0], data[1]]);
            out.manufacturer_data.insert(company, data[2..].to_vec());
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flags_name_and_manufacturer() {
        // len=2 type=0x01 flags=0x06 | len=4 type=0xFF company=0x004C data=[0x01,0x02]
        let record = [0x02, 0x01, 0x06, 0x04, 0xFF, 0x4C, 0x00, 0x01, 0x02];
        let mut out = ScanResult::default();
        parse_into(&record, &mut out);
        assert_eq!(out.manufacturer_data.get(&0x004C), Some(&vec![0x01, 0x02]));
    }

    #[test]
    fn parses_16bit_service_uuids() {
        // len=3 type=0x03 uuid=0x180F (little-endian 0x0F,0x18)
        let record = [0x03, 0x03, 0x0F, 0x18];
        let mut out = ScanResult::default();
        parse_into(&record, &mut out);
        assert_eq!(out.service_uuids, vec![crate::uuid16(0x180F)]);
    }

    #[test]
    fn ignores_truncated_structure() {
        // Claims 5 bytes but only 2 follow; must not panic.
        let record = [0x05, 0xFF, 0x4C, 0x00];
        let mut out = ScanResult::default();
        parse_into(&record, &mut out);
        assert!(out.manufacturer_data.is_empty());
    }
}
