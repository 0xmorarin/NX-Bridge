use std::error::Error;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::process::ExitCode;

use nxbridge::{Instance, PORT, Settings, Timing, find_console, pair};
use nxbridge_drive::{Drive, MountOptions};

const USAGE: &str = "\
usage:
  nxbridge pair <drive>
      Pair this computer with a console. Its SD card must be in this computer,
      for example as E:\\
  nxbridge connect <address> [<letter>]
      Show the SD card of a paired console as a read-only drive.
      The console's address is in its internet settings. It is remembered for
      nxbridge-tray, which keeps the drive available in the background.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["pair", sd] => pair_with(sd),
        ["connect", address] => connect(address, None),
        ["connect", address, letter] => connect(address, Some(letter)),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn pair_with(sd: &str) -> Result<(), Box<dyn Error>> {
    // "E:" alone means the current folder of that drive.
    let sd = if sd.ends_with(':') { format!("{sd}\\") } else { sd.into() };
    pair(&Settings::open()?, Path::new(&sd))?;
    println!("Paired. Put the SD card back and start the console.");
    Ok(())
}

fn connect(address: &str, letter: Option<&str>) -> Result<(), Box<dyn Error>> {
    let ip: IpAddr = address.parse().map_err(|_| "this is not an IP address")?;
    let letter = match letter.map(|l| l.trim_end_matches(':').chars().collect::<Vec<_>>()) {
        None => None,
        Some(chars) if chars.len() == 1 => Some(chars[0]),
        Some(_) => return Err("this is not a drive letter".into()),
    };
    // The console serves one connection at a time.
    let _instance = Instance::acquire()?.ok_or("NX Bridge is running already, quit it first")?;
    let settings = Settings::open()?;
    let addr = SocketAddr::new(ip, PORT);
    let client = find_console(&settings, addr, Timing::default().timeout)?;
    settings.set_address(addr)?;
    let drive = Drive::mount(client, MountOptions { letter, ..Default::default() })?;
    println!("The SD card is at {}. Press Enter to disconnect.", drive.mount_point());
    std::io::stdin().read_line(&mut String::new())?;
    Ok(())
}
