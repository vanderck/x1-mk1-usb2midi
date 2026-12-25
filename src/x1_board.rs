//! State of the controller: turns USB reports into MIDI messages, and MIDI messages into LEDs.
//! There's no USB nor MIDI I/O in here, see `x1_process.rs` for that.

use std::collections::HashSet;

use crate::conf::{YamlButton, YamlButtonType, YamlConfig, YamlReadPos};
use crate::utils::{encoder_steps, knob_to_midi};

const MIDI_CHANNEL: u8 = 0xB0;
const MIDI_CHANNEL_LED: u8 = 0xB2;
const MIDI_CHANNEL_HOTCUE: u8 = 0xB3;

const LED_COMMAND: u8 = 0x0C;
const LED_OFF: u8 = 0x00;
const LED_DIM: u8 = 0x05;
const LED_BRIGHT: u8 = 0x7F;
/// LEDs of the 16 buttons that are used as hotcues when the hotcue mode is on.
const HOTCUE_LEDS: std::ops::Range<usize> = 9..25;

/// First byte of the report which contains buttons. They're spread over 5 bytes, one bit each.
const BUTTONS_OFFSET: usize = 1;
const BUTTONS_LEN: u8 = 5;

pub const REPORT_LEN: usize = 24;
pub const LEDS_LEN: usize = 32;

pub type Report = [u8; REPORT_LEN];
pub type Leds = [u8; LEDS_LEN];
pub type MidiMessage = [u8; 3];

/// The first byte isn't a LED but the command telling the controller that LEDs are following.
const INITIAL_LEDS: Leds = {
    let mut leds = [LED_DIM; LEDS_LEN];
    leds[0] = LED_COMMAND;
    leds[31] = LED_OFF; // HOTCUE is only lit when the hotcue mode is on
    leds
};

#[derive(Clone, Copy)]
struct Bit {
    byte: usize,
    mask: u8,
}

impl Bit {
    fn is_set(self, report: &Report) -> bool {
        report[self.byte] & self.mask != 0
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ButtonKind {
    /// Only sends a message when pressed.
    Toggle,
    /// Sends a message when pressed, and another one when released.
    Hold,
    /// Same as `Hold`, but only when the hotcue mode is on.
    Hotcue,
}

struct Button {
    kind: ButtonKind,
    bit: Bit,
    led: Option<usize>,
    midi_ctrl_ch: u8,
    hotcue_ignore: bool,
    is_shift: bool,
    /// MIDI channel on which the press has been sent, as long as its release hasn't been.
    pressed_on: Option<u8>,
    /// The DJ software sends the state of this button on its own MIDI control.
    led_follows_host: bool,
}

struct Knob {
    high: usize,
    low: usize,
    midi_ctrl_ch: u8,
    prev: Option<u8>,
}

struct Encoder {
    byte: usize,
    pos: YamlReadPos,
    midi_ctrl_ch: u8,
    prev: Option<u8>,
}

enum Control {
    Button(Button),
    Knob(Knob),
    Encoder(Encoder),
}

pub struct X1mk1Board {
    controls: Vec<Control>,
    shift_bit: Option<Bit>,
    hotcue_bit: Option<Bit>,
    hotcue_led: Option<usize>,
    hotcue: bool,
    leds: Leds,
    leds_hotcue: [u8; HOTCUE_LEDS.end - HOTCUE_LEDS.start],
    prev_report: Report,
}

impl X1mk1Board {
    pub fn from_yaml(yaml_config: &YamlConfig) -> Result<Self, String> {
        let mut board = X1mk1Board {
            controls: Vec::with_capacity(yaml_config.buttons.len()),
            shift_bit: None,
            hotcue_bit: None,
            hotcue_led: None,
            hotcue: false,
            leds: INITIAL_LEDS,
            leds_hotcue: [LED_DIM; HOTCUE_LEDS.end - HOTCUE_LEDS.start],
            prev_report: [0; REPORT_LEN],
        };
        let mut names = HashSet::new();
        for yaml_button in &yaml_config.buttons {
            let name = yaml_button.name.as_str();
            if !names.insert(name) {
                return Err(format!("{name} is defined more than once"));
            }
            let control = Control::from_yaml(yaml_button).map_err(|e| format!("{name}: {e}"))?;
            if let Control::Button(button) = &control {
                match (name, button.kind) {
                    ("SHIFT", ButtonKind::Hold) => board.shift_bit = Some(button.bit),
                    ("HOTCUE", ButtonKind::Toggle) => {
                        board.hotcue_bit = Some(button.bit);
                        board.hotcue_led = button.led;
                    }
                    _ => {}
                }
            }
            board.controls.push(control);
        }
        Ok(board)
    }

    /// Returns the MIDI messages to send for what changed since the previous report.
    pub fn handle_report(&mut self, report: &Report) -> Vec<MidiMessage> {
        let prev_report = std::mem::replace(&mut self.prev_report, *report);
        let was_pressed = |bit: Bit| bit.is_set(&prev_report);
        let is_pressed = |bit: Bit| bit.is_set(report);

        // SHIFT and HOTCUE change the meaning of all other controls so they have to go first.
        let shift = self.shift_bit.is_some_and(is_pressed) as u8;
        if self
            .hotcue_bit
            .is_some_and(|bit| is_pressed(bit) && !was_pressed(bit))
        {
            self.hotcue = !self.hotcue;
            if let Some(led) = self.hotcue_led {
                self.leds[led] = if self.hotcue {
                    LED_BRIGHT
                } else {
                    INITIAL_LEDS[led]
                };
            }
        }

        let mut messages = Vec::new();
        for control in &mut self.controls {
            match control {
                Control::Button(button) => {
                    let pressed = is_pressed(button.bit);
                    // Whatever the current mode is, what has been pressed must be released:
                    // otherwise it would be stuck on the other side.
                    if !pressed {
                        if let Some(channel) = button.pressed_on.take() {
                            messages.push([channel, button.midi_ctrl_ch, 0]);
                            if let Some(led) = button.led.filter(|_| !button.led_follows_host) {
                                self.leds[led] = INITIAL_LEDS[led];
                            }
                        }
                        continue;
                    }
                    // Buttons are compared to the previous report, rather than to the last time
                    // they were active: a button that is held while the hotcue mode changes hasn't
                    // been pressed again.
                    if was_pressed(button.bit) || !button.is_active(self.hotcue) {
                        continue;
                    }
                    let channel = match button.kind {
                        _ if button.is_shift => MIDI_CHANNEL,
                        ButtonKind::Hotcue => MIDI_CHANNEL_HOTCUE + shift,
                        ButtonKind::Toggle | ButtonKind::Hold => MIDI_CHANNEL + shift,
                    };
                    messages.push([channel, button.midi_ctrl_ch, 127]);
                    if button.kind != ButtonKind::Toggle {
                        button.pressed_on = Some(channel);
                    }
                }
                Control::Knob(knob) => {
                    let curr = knob_to_midi(report[knob.high], report[knob.low]);
                    if knob.prev.replace(curr) != Some(curr) {
                        messages.push([MIDI_CHANNEL + shift, knob.midi_ctrl_ch, curr]);
                    }
                }
                Control::Encoder(encoder) => {
                    let curr = match encoder.pos {
                        YamlReadPos::Start => report[encoder.byte] & 0x0F,
                        YamlReadPos::End => report[encoder.byte] >> 4,
                    };
                    // The first position is only a reference: the encoder hasn't been turned yet.
                    let prev = encoder.prev.replace(curr).unwrap_or(curr);
                    let steps = encoder_steps(prev, curr);
                    let value = if steps > 0 { 1 } else { 127 };
                    for _ in 0..steps.unsigned_abs() {
                        messages.push([MIDI_CHANNEL + shift, encoder.midi_ctrl_ch, value]);
                    }
                }
            }
        }
        messages
    }

    /// Updates LEDs from a MIDI message sent by the DJ software.
    /// It can send anything (clock, notes...) so messages which aren't for LEDs are ignored.
    pub fn handle_midi(&mut self, message: &[u8]) {
        let &[status, index, value] = message else {
            return;
        };
        let index = index as usize;
        match status {
            // 0 is the LED command: overwriting it would send another command to the controller.
            MIDI_CHANNEL_LED if (1..LEDS_LEN).contains(&index) => self.leds[index] = value,
            MIDI_CHANNEL_HOTCUE if index < self.leds_hotcue.len() => {
                self.leds_hotcue[index] = if value != 0 { LED_BRIGHT } else { LED_DIM };
            }
            // Many softwares, unlike Traktor, send the state of a button on the MIDI control it is
            // mapped to. HOTCUE is excluded as its LED shows the mode, which is handled here.
            MIDI_CHANNEL => {
                for control in &mut self.controls {
                    if let Control::Button(button) = control {
                        let Some(led) = button.led.filter(|_| button.kind != ButtonKind::Hotcue)
                        else {
                            continue;
                        };
                        if usize::from(button.midi_ctrl_ch) == index && self.hotcue_led != Some(led)
                        {
                            self.leds[led] = if value != 0 { LED_BRIGHT } else { LED_DIM };
                            button.led_follows_host = true;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Returns the LEDs in the format expected by the controller.
    pub fn leds(&self) -> Leds {
        let mut leds = self.leds;
        if self.hotcue {
            leds[HOTCUE_LEDS].copy_from_slice(&self.leds_hotcue);
        }
        leds
    }
}

impl Control {
    fn from_yaml(yaml: &YamlButton) -> Result<Self, String> {
        let midi_ctrl_ch = yaml.midi_ctrl_ch;
        if midi_ctrl_ch > 127 {
            return Err(format!("midi_ctrl_ch must be 0 to 127, not {midi_ctrl_ch}"));
        }
        let kind = match yaml.button_type {
            YamlButtonType::Toggle => ButtonKind::Toggle,
            YamlButtonType::Hold => ButtonKind::Hold,
            YamlButtonType::Hotcue => ButtonKind::Hotcue,
            YamlButtonType::Knob => {
                return Ok(Control::Knob(Knob {
                    high: report_index("read_i", Some(yaml.read_i), REPORT_LEN as u8)?,
                    low: report_index("read_j", yaml.read_j, REPORT_LEN as u8)?,
                    midi_ctrl_ch,
                    prev: None,
                }));
            }
            YamlButtonType::Encoder => {
                return Ok(Control::Encoder(Encoder {
                    byte: report_index("read_i", Some(yaml.read_i), REPORT_LEN as u8)?,
                    pos: yaml.read_pos.ok_or("read_pos is missing")?,
                    midi_ctrl_ch,
                    prev: None,
                }));
            }
        };
        let led = match yaml.write_idx.map(usize::from) {
            Some(led) if !(1..LEDS_LEN).contains(&led) => {
                return Err(format!("write_idx must be 1 to 31, not {led}"));
            }
            led => led,
        };
        Ok(Control::Button(Button {
            kind,
            bit: Bit {
                byte: BUTTONS_OFFSET + report_index("read_i", Some(yaml.read_i), BUTTONS_LEN)?,
                mask: 1 << report_index("read_j", yaml.read_j, 8)?,
            },
            led,
            midi_ctrl_ch,
            hotcue_ignore: yaml.hotcue_ignore,
            is_shift: yaml.name == "SHIFT",
            pressed_on: None,
            led_follows_host: false,
        }))
    }
}

impl Button {
    fn is_active(&self, hotcue: bool) -> bool {
        match self.kind {
            ButtonKind::Hotcue => hotcue,
            ButtonKind::Toggle | ButtonKind::Hold => !(hotcue && self.hotcue_ignore),
        }
    }
}

fn report_index(field: &str, index: Option<u8>, len: u8) -> Result<usize, String> {
    match index {
        Some(index) if index < len => Ok(index.into()),
        Some(index) => Err(format!("{field} must be 0 to {}, not {index}", len - 1)),
        None => Err(format!("{field} is missing")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conf::default_config;

    // Byte of the report and mask of some buttons, as defined in board.yml
    const PLAY_A: (usize, u8) = (1, 0b0000_0001); // also HOTCUE 4 of deck A
    const CUE_A: (usize, u8) = (1, 0b0000_0010); // also HOTCUE 3 of deck A
    const LOOP_A: (usize, u8) = (4, 0b0000_0100);
    const SHIFT: (usize, u8) = (5, 0b0001_0000);
    const HOTCUE: (usize, u8) = (5, 0b1000_0000);
    const BROWSE_A: usize = 6;

    const HOTCUE_PRESSED: MidiMessage = [0xB0, 46, 127];

    /// A board which already got the initial position of its knobs.
    fn board() -> X1mk1Board {
        let mut board = X1mk1Board::from_yaml(&default_config()).unwrap();
        board.handle_report(&[0; REPORT_LEN]);
        board
    }

    fn pressed(buttons: &[(usize, u8)]) -> Report {
        let mut report = [0; REPORT_LEN];
        for (byte, mask) in buttons {
            report[*byte] |= mask;
        }
        report
    }

    fn browse_a(position: u8) -> Report {
        let mut report = [0; REPORT_LEN];
        report[BROWSE_A] = position;
        report
    }

    fn yaml_button(fields: &str) -> Result<X1mk1Board, String> {
        let yaml = format!("buttons: [{{name: A, midi_ctrl_ch: 1, {fields}}}]");
        X1mk1Board::from_yaml(&YamlConfig::parse(&yaml).unwrap())
    }

    #[test]
    fn toggle_only_sends_presses() {
        let mut board = board();
        assert_eq!(board.handle_report(&pressed(&[PLAY_A])), [[0xB0, 40, 127]]);
        assert!(board.handle_report(&pressed(&[PLAY_A])).is_empty());
        assert!(board.handle_report(&pressed(&[])).is_empty());
    }

    #[test]
    fn hold_sends_presses_and_releases() {
        let mut board = board();
        assert_eq!(board.handle_report(&pressed(&[CUE_A])), [[0xB0, 36, 127]]);
        assert!(board.handle_report(&pressed(&[CUE_A])).is_empty());
        assert_eq!(board.handle_report(&pressed(&[])), [[0xB0, 36, 0]]);
    }

    #[test]
    fn shift_changes_the_channel_of_other_controls_only() {
        let mut board = board();
        assert_eq!(
            board.handle_report(&pressed(&[SHIFT, PLAY_A])),
            [[0xB0, 45, 127], [0xB1, 40, 127]]
        );
        assert_eq!(board.handle_report(&pressed(&[])), [[0xB0, 45, 0]]);
    }

    #[test]
    fn release_is_sent_on_the_channel_of_the_press() {
        let mut board = board();
        board.handle_report(&pressed(&[SHIFT, CUE_A]));
        assert_eq!(
            board.handle_report(&pressed(&[CUE_A])),
            [[0xB0, 45, 0]],
            "CUE is still held"
        );
        assert_eq!(board.handle_report(&pressed(&[])), [[0xB1, 36, 0]]);
    }

    #[test]
    fn hotcue_mode_changes_the_buttons_of_the_decks() {
        let mut board = board();
        assert_eq!(board.handle_report(&pressed(&[HOTCUE])), [HOTCUE_PRESSED]);
        assert!(board.handle_report(&pressed(&[])).is_empty());
        assert_eq!(board.handle_report(&pressed(&[PLAY_A])), [[0xB3, 15, 127]]);
        assert_eq!(board.handle_report(&pressed(&[])), [[0xB3, 15, 0]]);
    }

    #[test]
    fn button_held_while_leaving_hotcue_mode_is_not_pressed_again() {
        let mut board = board();
        board.handle_report(&pressed(&[HOTCUE]));
        board.handle_report(&pressed(&[PLAY_A]));
        assert_eq!(
            board.handle_report(&pressed(&[HOTCUE, PLAY_A])),
            [HOTCUE_PRESSED],
            "PLAY would start or stop the deck"
        );
        assert_eq!(board.handle_report(&pressed(&[])), [[0xB3, 15, 0]]);
    }

    #[test]
    fn button_held_while_entering_hotcue_mode_is_released() {
        let mut board = board();
        board.handle_report(&pressed(&[CUE_A]));
        assert_eq!(
            board.handle_report(&pressed(&[HOTCUE, CUE_A])),
            [HOTCUE_PRESSED]
        );
        assert_eq!(board.handle_report(&pressed(&[])), [[0xB0, 36, 0]]);
    }

    #[test]
    fn knobs_send_their_initial_position_then_changes() {
        let mut board = X1mk1Board::from_yaml(&default_config()).unwrap();
        let mut report = [0; REPORT_LEN];
        (report[16], report[17]) = (0x0F, 0xFF); // FX1 dry/wet
        let messages = board.handle_report(&report);
        assert_eq!(messages.len(), 8);
        assert!(messages.contains(&[0xB0, 0, 127]));
        assert!(messages.contains(&[0xB0, 1, 0]));

        assert!(board.handle_report(&report).is_empty());
        (report[16], report[17]) = (0x08, 0x00);
        assert_eq!(board.handle_report(&report), [[0xB0, 0, 64]]);
    }

    #[test]
    fn encoders_send_one_message_per_step() {
        let mut board = board();
        let (clockwise, counterclockwise) = ([0xB0, 16, 1], [0xB0, 16, 127]);
        assert_eq!(board.handle_report(&browse_a(1)), [clockwise]);
        assert_eq!(board.handle_report(&browse_a(0)), [counterclockwise]);
        assert_eq!(board.handle_report(&browse_a(14)), [counterclockwise; 2]);
        assert_eq!(board.handle_report(&browse_a(1)), [clockwise; 3]);
        // The 4 most significant bits are for the other encoder
        assert_eq!(board.handle_report(&browse_a(0x11)), [[0xB0, 17, 1]]);
    }

    #[test]
    fn encoders_do_not_move_when_plugged_in() {
        let mut board = X1mk1Board::from_yaml(&default_config()).unwrap();
        let messages = board.handle_report(&browse_a(0x5A));
        assert!(messages.iter().all(|[_, ctrl, _]| *ctrl < 8), "only knobs");
    }

    #[test]
    fn midi_messages_update_leds() {
        let mut board = board();
        board.handle_midi(&[0xB2, 24, 100]);
        assert_eq!(board.leds()[24], 100);

        // LEDs for hotcues are only shown when the hotcue mode is on
        board.handle_midi(&[0xB3, 15, 1]);
        assert_eq!(board.leds()[24], 100);
        board.handle_report(&pressed(&[HOTCUE]));
        assert_eq!(board.leds()[24], LED_BRIGHT);
        assert_eq!(board.leds()[23], LED_DIM);
    }

    #[test]
    fn leds_follow_the_midi_control_of_their_button() {
        let mut board = board();
        board.handle_midi(&[0xB0, 40, 127]); // PLAY of deck A
        assert_eq!(board.leds()[24], LED_BRIGHT);
        board.handle_midi(&[0xB0, 40, 0]);
        assert_eq!(board.leds()[24], LED_DIM);

        // The software knows better than us whether a LED is on once the button is released
        board.handle_report(&pressed(&[CUE_A]));
        board.handle_midi(&[0xB0, 36, 127]);
        board.handle_report(&pressed(&[]));
        assert_eq!(board.leds()[22], LED_BRIGHT);
    }

    #[test]
    fn hold_buttons_are_dimmed_on_release_when_the_software_uses_led_messages() {
        let mut board = board();
        board.handle_report(&pressed(&[CUE_A]));
        board.handle_midi(&[0xB2, 22, 127]);
        assert_eq!(board.leds()[22], LED_BRIGHT);
        board.handle_report(&pressed(&[]));
        assert_eq!(board.leds()[22], LED_DIM);
    }

    #[test]
    fn unexpected_midi_messages_are_ignored() {
        let mut board = board();
        for message in [
            &[][..],
            &[0xF8],                         // Clock
            &[0xC2, 1],                      // Program change
            &[0x92, 5, 127],                 // Note
            &[0xF0, 0x7E, 0x00, 0x06, 0xF7], // SysEx
            &[0xB2, 0, 127],                 // Not a LED, but the LED command
            &[0xB0, 0, 127],                 // A knob
            &[0xB0, 24, 127],                // A button without LED
            &[0xB0, 46, 127],                // HOTCUE
            &[0xB1, 40, 127],                // PLAY with SHIFT
            &[0xB2, 32, 127],
            &[0xB3, 16, 127],
            &[0xB3, 127, 127],
        ] {
            board.handle_midi(message);
            assert_eq!(board.leds(), INITIAL_LEDS, "after {message:?}");
        }
    }

    #[test]
    fn hotcue_led_follows_the_hotcue_mode() {
        let mut board = board();
        assert_eq!(board.leds()[31], LED_OFF);
        board.handle_report(&pressed(&[HOTCUE]));
        assert_eq!(board.leds()[31], LED_BRIGHT);
        board.handle_report(&pressed(&[]));
        board.handle_report(&pressed(&[HOTCUE]));
        assert_eq!(board.leds()[31], LED_OFF);
    }

    #[test]
    fn buttons_without_led_leave_other_leds_alone() {
        let mut board = board();
        for led in 1..LEDS_LEN as u8 {
            board.handle_midi(&[0xB2, led, 99]);
        }
        let leds = board.leds();
        board.handle_report(&pressed(&[LOOP_A]));
        board.handle_report(&pressed(&[]));
        assert_eq!(board.leds(), leds);
    }

    #[test]
    fn invalid_buttons_are_rejected() {
        assert!(yaml_button("type: Hold, read_i: 4, read_j: 7, write_idx: 31").is_ok());
        for (fields, error) in [
            ("type: Hold, read_i: 5, read_j: 0", "A: read_i must be"),
            ("type: Hold, read_i: 0, read_j: 8", "A: read_j must be"),
            ("type: Hold, read_i: 0", "A: read_j is missing"),
            (
                "type: Hold, read_i: 0, read_j: 0, write_idx: 0",
                "A: write_idx must be",
            ),
            (
                "type: Hold, read_i: 0, read_j: 0, write_idx: 32",
                "A: write_idx must be",
            ),
            ("type: Knob, read_i: 24, read_j: 0", "A: read_i must be"),
            ("type: Encoder, read_i: 6", "A: read_pos is missing"),
        ] {
            let e = yaml_button(fields).err().unwrap_or_default();
            assert!(e.starts_with(error), "{fields}: {e}");
        }
    }

    #[test]
    fn duplicated_buttons_are_rejected() {
        let mut config = default_config();
        config.buttons.push(config.buttons[0].clone());
        let e = X1mk1Board::from_yaml(&config).err().unwrap();
        assert_eq!(e, "SHIFT is defined more than once");
    }
}
