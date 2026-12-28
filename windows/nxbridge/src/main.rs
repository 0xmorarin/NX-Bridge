use std::error::Error;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use nxbridge::{Settings, pair};
use nxbridge_core::tls::{Fingerprint, TlsConnector};
use nxbridge_core::{Client, Remote, RemoteError};
use nxbridge_drive::{Drive, MountOptions};

const PORT: u16 = 28771;
/// A console that is loading a game can be silent for more than ten seconds.
const TIMEOUT: Duration = Duration::from_secs(30);

const USAGE: &str = "\
usage:
  nxbridge pair <drive>
      Pair this computer with a console. Its SD card must be in this computer,
      for example as E:\\
  nxbridge connect <address> [<letter>]
      Show the SD card of a paired console as a read-only drive.
      The console's address is in its internet settings.";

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

/// Finds out which of the paired consoles is at `addr`.
fn find_console(settings: &Settings, addr: SocketAddr) -> Result<Client<TlsConnector>, Box<dyn Error>> {
    let identity = settings.identity()?;
    let consoles: Vec<Fingerprint> = settings.consoles()?;
    if consoles.is_empty() {
        return Err("no console is paired with this computer yet".into());
    }
    let mut refusal = None;
    for console in consoles {
        let mut client = Client::new(TlsConnector::new(addr, console, &identity, TIMEOUT)?);
        match client.reconnect() {
            Ok(()) => return Ok(client),
            Err(RemoteError::Disconnected) => return Err("the console cannot be reached".into()),
            Err(e) => refusal = Some(e),
        }
    }
    let why = refusal.map(|e| e.to_string()).unwrap_or_default();
    Err(format!("this console and this computer are not paired ({why})").into())
}

fn connect(address: &str, letter: Option<&str>) -> Result<(), Box<dyn Error>> {
    let ip: IpAddr = address.parse().map_err(|_| "this is not an IP address")?;
    let letter = match letter.map(|l| l.trim_end_matches(':').chars().collect::<Vec<_>>()) {
        None => None,
        Some(chars) if chars.len() == 1 => Some(chars[0]),
        Some(_) => return Err("this is not a drive letter".into()),
    };
    let client = find_console(&Settings::open()?, SocketAddr::new(ip, PORT))?;
    let drive = Drive::mount(client, MountOptions { letter, ..Default::default() })?;
    println!("The SD card is at {}. Press Enter to disconnect.", drive.mount_point());
    std::io::stdin().read_line(&mut String::new())?;
    Ok(())
}
