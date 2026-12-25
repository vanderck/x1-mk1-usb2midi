use std::time::Duration;

use rusb::{DeviceHandle, UsbContext};

/// Name of the MIDI ports of a controller: its serial number or, if it can't be read, the USB port
/// it is plugged in. Both stay the same when the controller is unplugged and plugged back.
pub fn get_device_name<T: UsbContext>(handle: &DeviceHandle<T>) -> String {
    match read_serial_number(handle) {
        Ok(serial_number) if !serial_number.is_empty() => serial_number,
        result => {
            let device = handle.device();
            let ports: Vec<String> = device
                .port_numbers()
                .unwrap_or_default()
                .iter()
                .map(u8::to_string)
                .collect();
            let name = format!("X1MK1-USB{}-{}", device.bus_number(), ports.join("."));
            eprintln!("No serial number ({result:?}), using {name} instead");
            name
        }
    }
}

fn read_serial_number<T: UsbContext>(handle: &DeviceHandle<T>) -> rusb::Result<String> {
    let timeout = Duration::from_secs(1);
    let descriptor = handle.device().device_descriptor()?;
    let language = *handle
        .read_languages(timeout)?
        .first()
        .ok_or(rusb::Error::NotFound)?;
    let serial_number = handle.read_serial_number_string(language, &descriptor, timeout)?;
    Ok(serial_number.trim().to_uppercase())
}

/// Converts the 12 bits position of a knob to a MIDI value (0 to 127).
pub fn knob_to_midi(high: u8, low: u8) -> u8 {
    let position = u16::from_be_bytes([high, low]).min(0xFFF);

    (position as f32 / 0xFFF as f32 * 127.0).round() as u8
}

/// Number of steps between two positions of an encoder: positive when turned clockwise.
/// Encoders count from 0 to 15 and wrap around, so take the shortest way between both positions.
pub fn encoder_steps(prev: u8, curr: u8) -> i8 {
    let steps = (curr.wrapping_sub(prev) & 0x0F) as i8;
    if steps < 8 {
        steps
    } else {
        steps - 16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knob_covers_the_whole_midi_range() {
        assert_eq!(knob_to_midi(0x00, 0x00), 0);
        assert_eq!(knob_to_midi(0x08, 0x00), 64);
        assert_eq!(knob_to_midi(0x0F, 0xFF), 127);
    }

    #[test]
    fn knob_never_exceeds_the_midi_range() {
        assert_eq!(knob_to_midi(0x10, 0x00), 127);
        assert_eq!(knob_to_midi(0xFF, 0xFF), 127);
    }

    #[test]
    fn encoder_steps_take_the_shortest_way() {
        assert_eq!(encoder_steps(3, 3), 0);
        assert_eq!(encoder_steps(3, 4), 1);
        assert_eq!(encoder_steps(4, 3), -1);
        assert_eq!(encoder_steps(15, 0), 1);
        assert_eq!(encoder_steps(0, 15), -1);
        assert_eq!(encoder_steps(14, 1), 3);
        assert_eq!(encoder_steps(1, 14), -3);
    }
}
