use std::sync::mpsc;

use rusb::{Device, UsbContext};

pub struct HotPlugHandler<T: UsbContext> {
    pub sender: mpsc::Sender<Device<T>>,
}

impl<T: UsbContext> rusb::Hotplug<T> for HotPlugHandler<T> {
    // This is called from within libusb: it must not panic, nor do any (synchronous) USB transfer.
    fn device_arrived(&mut self, device: Device<T>) {
        println!("🟢 Device arrived {:?}", device);
        if self.sender.send(device).is_err() {
            eprintln!("Device ignored: nothing is handling new devices anymore");
        }
    }

    fn device_left(&mut self, device: Device<T>) {
        println!("🟠 Device left {:?}", device);
    }
}
