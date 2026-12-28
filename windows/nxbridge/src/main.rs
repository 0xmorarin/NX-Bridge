use std::error::Error;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;

use nxbridge::{
    Instance, Overview, PORT, Settings, Timing, find_console, mount_console, pair, remove_others, reset,
    unpair,
};
use nxbridge_backup::{Damage, Folders, check, environment_words, kind_word};

const USAGE: &str = "\
usage:
  nxbridge pair <drive>
      Pair this computer with a console. Its SD card must be in this computer,
      for example as E:\\
  nxbridge unpair <drive>
      End the pairing of this computer.
  nxbridge unpair-others <drive>
      End the pairings of all other computers, for example of a lost one.
  nxbridge reset <drive>
      End the pairings of all computers, including this one, and delete the
      console's key. Only needed if it is damaged.
  nxbridge check-backups [<folder>]
      Read all backups and compare them with their descriptions.
  nxbridge connect <address> [<letter>]
      Show the SD card of a paired console as a read-only drive.
      The console's address is in its internet settings. Use this if
      nxbridge-tray, which does the same in the background, does not find it.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["pair", sd] => pair_with(sd),
        ["unpair", sd] => unpair_from(sd),
        ["unpair-others", sd] => remove_others_from(sd),
        ["reset", sd] => reset_console(sd),
        ["check-backups"] => check_backups(None),
        ["check-backups", folder] => check_backups(Some(folder)),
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

/// "E:" alone would mean the current folder of that drive.
fn root(drive: &str) -> PathBuf {
    if drive.ends_with(':') { format!("{drive}\\").into() } else { drive.into() }
}

fn unpair_from(sd: &str) -> Result<(), Box<dyn Error>> {
    let was_paired = unpair(&Settings::open()?, &root(sd))?;
    println!("{}", if was_paired { "The pairing has ended." } else { "This computer was not paired." });
    Ok(())
}

fn remove_others_from(sd: &str) -> Result<(), Box<dyn Error>> {
    let count = remove_others(&Settings::open()?, &root(sd))?;
    println!("Pairings ended: {count}");
    Ok(())
}

fn reset_console(sd: &str) -> Result<(), Box<dyn Error>> {
    reset(&Settings::open()?, &root(sd))?;
    println!("All pairings have ended. Pair the computers again.");
    Ok(())
}

fn pair_with(sd: &str) -> Result<(), Box<dyn Error>> {
    pair(&Settings::open()?, &root(sd))?;
    println!("Paired. Put the SD card back and start the console.");
    Ok(())
}

/// One line for each backup, which other programs can read as well.
fn check_backups(folder: Option<&str>) -> Result<(), Box<dyn Error>> {
    let root = match folder {
        Some(folder) => PathBuf::from(folder),
        None => Settings::open()?.backup_folder()?.0,
    };
    if !root.is_dir() {
        return Err(format!("there is no folder {}", root.display()).into());
    }
    let folders = Folders::new(root);
    let (mut sound, mut damaged) = (0, 0);
    for backup in folders.list()? {
        let place = backup.folder.strip_prefix(folders.root()).unwrap_or(&backup.folder).display();
        match check(&backup.folder) {
            Ok(m) => {
                sound += 1;
                println!(
                    "sound\t{place}\t{:016x}\t{}\t{}\t{}\trevision {}\t{} files\t{} bytes",
                    m.save.title,
                    kind_word(m.save.kind),
                    environment_words(m.save.environment),
                    if m.is_automatic { "automatic" } else { "by-user" },
                    m.revision.map_or("unknown".into(), |r| r.to_string()),
                    m.files.len(),
                    m.len(),
                );
            }
            // Without the names of files, as this may be shown to others.
            Err(damage) => {
                damaged += 1;
                let what = match damage {
                    Damage::Manifest => "the description is missing or damaged".into(),
                    Damage::Missing(_) => "something is missing".into(),
                    Damage::Different(_) => "a file has other content".into(),
                    Damage::Extra(_) => "there is something that was not backed up".into(),
                    Damage::Local(e) => format!("could not be read: {e}"),
                };
                println!("damaged\t{place}\t{what}");
            }
        }
    }
    let unfinished = folders.unfinished()?;
    println!("total\tsound {sound}\tdamaged {damaged}\tunfinished {unfinished}");
    if damaged > 0 { Err("not all backups are sound".into()) } else { Ok(()) }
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
    // This one does not tell the other programs what it does.
    settings.set_overview(&Overview::default())?;
    let addr = SocketAddr::new(ip, PORT);
    let (console, client) = find_console(&settings, addr, Timing::default().timeout)?;
    settings.set_address(console, addr)?;
    let (_drive, place) = mount_console(&settings, console, client, letter)?;
    println!("The SD card is at {place}. Press Enter to disconnect.");
    std::io::stdin().read_line(&mut String::new())?;
    Ok(())
}
