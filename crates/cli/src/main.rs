use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};
use vpci_core::{Event, ProfileDirectory, Session, Status, list_vms};

const USAGE: &str = "Usage: vpci list | vpci profiles | vpci check <profile folder> | vpci attach <VM name> <profile folder> [--log]";
static DETACH: AtomicBool = AtomicBool::new(false);

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn SetConsoleCtrlHandler(handler: Option<extern "system" fn(u32) -> i32>, add: i32) -> i32;
}

extern "system" fn console_control(kind: u32) -> i32 {
    if matches!(kind, 0 | 1) {
        DETACH.store(true, Ordering::Release);
        return 1;
    }
    0
}

struct ConsoleHandler;

impl ConsoleHandler {
    fn install() -> Result<Self, String> {
        if unsafe { SetConsoleCtrlHandler(Some(console_control), 1) } == 0 {
            return Err(format!(
                "SetConsoleCtrlHandler: {}",
                io::Error::last_os_error()
            ));
        }
        let handler = Self;
        // Re-enable Ctrl+C after CREATE_NEW_PROCESS_GROUP.
        if unsafe { SetConsoleCtrlHandler(None, 0) } == 0 {
            return Err(format!("Enable Ctrl+C: {}", io::Error::last_os_error()));
        }
        Ok(handler)
    }
}

impl Drop for ConsoleHandler {
    fn drop(&mut self) {
        unsafe { SetConsoleCtrlHandler(Some(console_control), 0) };
    }
}

fn load_profile(id: &str) -> Result<vpci_core::Profile, String> {
    let profile = ProfileDirectory::beside_executable()?.load(id)?;
    if let Some(backend) = &profile.backend {
        return Err(format!(
            "Profile {id:?} requires the dedicated host for {backend:?}."
        ));
    }
    Ok(profile)
}

fn attach(name: String, id: &str, capture_access: bool) -> Result<(), String> {
    let profile = load_profile(id)?;
    let _apartment = vpci_core::initialize_com_security()?;
    let mut file: Option<File> = if capture_access {
        std::env::var_os("VPCI_LOG_PATH")
            .map(|path| OpenOptions::new().create(true).append(true).open(path))
            .transpose()
            .map_err(|error| format!("Open VPCI_LOG_PATH: {error}"))?
    } else {
        None
    };
    let _handler = ConsoleHandler::install()?;
    let session = Session::attach_by_name(name, profile, None, capture_access)?;
    let mut previous = Status::Attaching;
    let mut out = io::stdout();
    loop {
        if DETACH.load(Ordering::Acquire) {
            session.request_detach();
        }
        let status = session.status();
        // Bound each batch so continuous PCI traffic cannot delay stop handling.
        let batch = if status.is_finished() {
            usize::MAX
        } else {
            256
        };
        for _ in 0..batch {
            let Some(entry) = session.next_event() else {
                break;
            };
            if capture_access || matches!(&entry.event, Event::Diagnostic(_)) {
                let _ = writeln!(out, "{entry}");
                if let Some(file) = &mut file {
                    let _ = writeln!(file, "{entry}");
                }
            }
        }
        if status != previous {
            match &status {
                Status::Attached => {
                    let _ = writeln!(out, "Attached. Press Ctrl+C to detach.");
                }
                Status::Detaching => {
                    let _ = writeln!(out, "Detaching…");
                }
                _ => {}
            }
            previous = status.clone();
        }
        let _ = out.flush();
        match status {
            Status::Detached => return Ok(()),
            Status::Failed(error) => return Err(error),
            _ => thread::sleep(Duration::from_millis(10)),
        }
    }
}

fn run() -> Result<(), String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [command] if command == "list" => {
            let mut out = io::stdout().lock();
            for vm in list_vms()? {
                writeln!(out, "{}\t{}\t{}", vm.name, vm.state_label(), vm.id)
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        }
        [command] if command == "--help" || command == "-h" => {
            println!("{USAGE}");
            Ok(())
        }
        [command] if command == "profiles" => {
            for entry in ProfileDirectory::beside_executable()?.list()? {
                match entry.profile {
                    Ok(profile) => println!("{}\t{}", entry.id, profile.name),
                    Err(error) => println!("{}\t{error}", entry.id),
                }
            }
            Ok(())
        }
        [command, id] if command == "check" => {
            let profile = load_profile(id)?;
            println!(
                "{}\t{:04x}:{:04x}",
                profile.name, profile.pci.vendor_id, profile.pci.device_id
            );
            Ok(())
        }
        [command, name, profile, flags @ ..] if command == "attach" && !name.is_empty() => {
            let capture_access = match flags {
                [] => false,
                [flag] if flag == "--log" => true,
                _ => return Err(USAGE.into()),
            };
            attach(name.clone(), profile, capture_access)
        }
        _ => Err(USAGE.into()),
    }
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}
