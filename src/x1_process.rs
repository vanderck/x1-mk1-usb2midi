//! USB and MIDI I/O of a controller. What to send is decided by `x1_board.rs`.

use std::error::Error;
use std::sync::mpsc;
use std::time::Duration;

use midir::os::unix::{VirtualInput, VirtualOutput};
use midir::{Ignore, MidiInput, MidiInputConnection, MidiOutput, MidiOutputConnection};
use rusb::{DeviceHandle, UsbContext};

use crate::x1_board::{X1mk1Board, REPORT_LEN};

const USB_CONFIG: u8 = 1;
const USB_INTERFACE: u8 = 0;
const USB_SETTING: u8 = 0;
const USB_WRITE_FD: u8 = 0x01;
const USB_UNLOCK_FD: u8 = 0x81;
const USB_READ_FD: u8 = 0x84;
const USB_TIMEOUT: Duration = Duration::from_millis(50);

const MIDI_CLIENT_NAME: &str = "MIDI Kontrol X1 Mk1";

pub struct X1mk1<T: UsbContext> {
    handle: DeviceHandle<T>,
    board: X1mk1Board,
    midi_conn_out: MidiOutputConnection,
    midi_rx: mpsc::Receiver<Vec<u8>>,
    _midi_conn_in: MidiInputConnection<()>, // Prevents the connection from being dropped
}

impl<T: UsbContext> X1mk1<T> {
    /// Takes control of the device and creates its virtual MIDI ports.
    pub fn new(
        handle: DeviceHandle<T>,
        name: &str,
        board: X1mk1Board,
    ) -> Result<Self, Box<dyn Error>> {
        configure_endpoint(&handle)?;

        let midi_conn_out = MidiOutput::new(MIDI_CLIENT_NAME)?
            .create_virtual(name)
            .map_err(|e| format!("cannot create MIDI output: {e}"))?;

        let (midi_tx, midi_rx) = mpsc::channel();
        let mut midi_in = MidiInput::new(MIDI_CLIENT_NAME)?;
        midi_in.ignore(Ignore::All); // MIDI clock, active sensing and sysex: useless for LEDs
        let midi_conn_in = midi_in
            .create_virtual(
                name,
                move |_stamp, message, _| {
                    // Only fails while disconnecting, when LEDs don't matter anymore.
                    let _ = midi_tx.send(message.to_vec());
                },
                (),
            )
            .map_err(|e| format!("cannot create MIDI input: {e}"))?;

        Ok(Self {
            handle,
            board,
            midi_conn_out,
            midi_rx,
            _midi_conn_in: midi_conn_in,
        })
    }

    /// Runs until the device is unplugged or stops working, so it always ends with an error.
    pub fn run(&mut self) -> rusb::Result<()> {
        let mut report = [0; REPORT_LEN];

        self.update_leds()?;
        loop {
            if self.receive_midi() {
                self.update_leds()?;
            }
            match self.handle.read_bulk(USB_READ_FD, &mut report, USB_TIMEOUT) {
                Ok(REPORT_LEN) => {
                    for message in self.board.handle_report(&report) {
                        if let Err(e) = self.midi_conn_out.send(&message) {
                            eprintln!("Error sending MIDI message {message:?}: {e}");
                        }
                    }
                    self.update_leds()?;
                }
                // rusb crate consider partially read data as ok but we do not.
                Ok(_) => {}
                // Weird timeout occurring when all knobs are at 0 position and no button is pressed.
                Err(rusb::Error::Timeout | rusb::Error::Interrupted) => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Handles all pending messages at once: DJ softwares usually send LEDs in bursts.
    fn receive_midi(&mut self) -> bool {
        let mut received = false;
        for message in self.midi_rx.try_iter() {
            self.board.handle_midi(&message);
            received = true;
        }
        received
    }

    fn update_leds(&self) -> rusb::Result<()> {
        match self
            .handle
            .write_bulk(USB_WRITE_FD, &self.board.leds(), USB_TIMEOUT)
        {
            Ok(_) => {}
            // LEDs are sent after each report so they will be up to date soon.
            Err(rusb::Error::Timeout) => {
                eprintln!("Timeout while updating LEDs");
                return Ok(());
            }
            Err(e) => return Err(e),
        }
        match self
            .handle
            .read_bulk(USB_UNLOCK_FD, &mut [0; 1], USB_TIMEOUT)
        {
            Ok(_) => Ok(()),
            Err(rusb::Error::NoDevice) => Err(rusb::Error::NoDevice),
            Err(e) => {
                eprintln!("Error reading from device: {:?}", e);
                Ok(())
            }
        }
    }
}

fn configure_endpoint<T: UsbContext>(handle: &DeviceHandle<T>) -> rusb::Result<()> {
    // Linux has a driver for the X1 Mk1 (snd-usb-caiaq) which has to let it go first.
    #[cfg(target_os = "linux")]
    if handle.kernel_driver_active(USB_INTERFACE).unwrap_or(false) {
        handle.detach_kernel_driver(USB_INTERFACE)?;
    }

    handle.set_active_configuration(USB_CONFIG)?;
    handle.claim_interface(USB_INTERFACE)?;
    handle.set_alternate_setting(USB_INTERFACE, USB_SETTING)
}
