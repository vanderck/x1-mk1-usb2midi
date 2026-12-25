#[cfg(target_os = "macos")]
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::error::Error;
use std::process;
use std::sync::mpsc::Sender;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use rusb::{Context, Device, HotplugBuilder, UsbContext};
#[cfg(target_os = "macos")]
use system_status_bar_macos::{sync_infinite_event_loop, Menu, MenuItem, StatusItem};

use crate::conf::YamlConfig;
use crate::usb_hotplug::HotPlugHandler;
use crate::utils::get_device_name;
use crate::x1_board::X1mk1Board;
use crate::x1_process::X1mk1;

mod conf;
mod usb_hotplug;
mod utils;
mod x1_board;
mod x1_process;

const USB_ID_VENDOR: u16 = 0x17cc;
const USB_ID_PRODUCT: u16 = 0x2305;

const RETRY_DELAY: Duration = Duration::from_secs(1);

/// All controllers seen since the app started, and whether they are currently connected.
type Status = BTreeMap<String, bool>;

#[derive(Clone)]
struct StatusUpdater {
    status: Arc<Mutex<Status>>,
    sender: Sender<Status>,
}

impl StatusUpdater {
    fn set(&self, name: &str, connected: bool) {
        let mut status = self.status.lock().unwrap();
        status.insert(name.to_string(), connected);
        // Nobody is listening when there's no menu bar.
        let _ = self.sender.send(status.clone());
    }
}

fn main() {
    let (sender_menu_bar, receiver_menu_bar) = mpsc::channel::<Status>();

    #[cfg(not(target_os = "macos"))]
    {
        drop(receiver_menu_bar);
        run_or_exit(sender_menu_bar);
    }

    #[cfg(target_os = "macos")]
    {
        thread::spawn(|| run_or_exit(sender_menu_bar));

        let status_item = RefCell::new(StatusItem::new("🎛️", build_menu(&Status::new())));

        sync_infinite_event_loop(receiver_menu_bar, move |status| {
            status_item.borrow_mut().set_menu(build_menu(&status));
        });
    }
}

#[cfg(target_os = "macos")]
fn build_menu(status: &Status) -> Menu {
    let mut items: Vec<MenuItem> = status
        .iter()
        .map(|(name, connected)| {
            let icon = if *connected { "🟢" } else { "🔴" };
            MenuItem::new(format!("{icon} {name}"), None, None)
        })
        .collect();
    if items.is_empty() {
        items.push(MenuItem::new("No controller found", None, None));
    }
    let quit = Box::new(|| process::exit(0));
    items.push(MenuItem::new("Quit", Some(quit), None));
    Menu::new(items)
}

fn run_or_exit(sender_menu_bar: Sender<Status>) {
    if let Err(e) = run(sender_menu_bar) {
        eprintln!("Error: {e}");
        process::exit(1);
    }
}

fn run(sender_menu_bar: Sender<Status>) -> Result<(), Box<dyn Error>> {
    let yaml_config = YamlConfig::load()?;
    // Boards are created when controllers are plugged in: check now that it's going to work.
    X1mk1Board::from_yaml(&yaml_config).map_err(|e| format!("invalid board.yml: {e}"))?;

    if !rusb::has_hotplug() {
        return Err("libusb compiled without hotplug support".into());
    }

    let context = Context::new()?;
    let (tx, rx) = mpsc::channel::<Device<Context>>();
    let _registration = HotplugBuilder::new()
        .enumerate(true)
        .vendor_id(USB_ID_VENDOR)
        .product_id(USB_ID_PRODUCT)
        .register(&context, Box::new(HotPlugHandler { sender: tx }))?;

    let status = StatusUpdater {
        status: Arc::default(),
        sender: sender_menu_bar,
    };
    thread::spawn(move || {
        for device in rx {
            let yaml_config = yaml_config.clone();
            let status = status.clone();
            // One thread per controller, so that a faulty one has no effect on the others.
            thread::spawn(move || run_device(&device, &yaml_config, &status));
        }
    });

    loop {
        match context.handle_events(None) {
            // Interrupted by a signal, for instance when the computer wakes up.
            Ok(()) | Err(rusb::Error::Interrupted) => {}
            Err(e) => {
                eprintln!("Error handling USB events: {e}");
                thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

/// Runs until the device is unplugged.
fn run_device(device: &Device<Context>, yaml_config: &YamlConfig, status: &StatusUpdater) {
    let mut last_error = String::new();
    loop {
        if let Err(e) = try_run_device(device, yaml_config, status) {
            let error = e.to_string();
            if error != last_error {
                eprintln!("{device:?}: {error}");
                last_error = error;
            }
        }
        // USB errors can be temporary (e.g. after the computer slept) and what prevented to use the
        // device can be fixed (e.g. another app using it), so try again as long as it's plugged in.
        thread::sleep(RETRY_DELAY);
        if !is_plugged_in(device) {
            return;
        }
    }
}

fn is_plugged_in(device: &Device<Context>) -> bool {
    match device.context().devices() {
        Ok(devices) => devices.iter().any(|d| d.as_raw() == device.as_raw()),
        Err(_) => false,
    }
}

/// Runs until something goes wrong, including the device being unplugged.
fn try_run_device(
    device: &Device<Context>,
    yaml_config: &YamlConfig,
    status: &StatusUpdater,
) -> Result<(), Box<dyn Error>> {
    let handle = device.open().map_err(|e| match e {
        rusb::Error::Access if cfg!(target_os = "linux") => {
            format!("cannot open device: {e}. Is the udev rule installed? See README.md")
        }
        e => format!("cannot open device: {e}"),
    })?;
    let name = get_device_name(&handle);

    let board = X1mk1Board::from_yaml(yaml_config)?;
    let result = X1mk1::new(handle, &name, board).and_then(|mut x1mk1| {
        println!("Reading from {name}");
        status.set(&name, true);
        Ok(x1mk1.run()?)
    });
    status.set(&name, false);
    result.map_err(|e| format!("{name} disconnected: {e}").into())
}
