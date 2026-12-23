use autokeylight::{
    config::Config,
    daemon::{self, BUS_NAME, OBJECT_PATH},
    status::Status,
};
use clap::{Parser, Subcommand};
use std::{path::PathBuf, process::ExitCode, time::Duration};
use zbus::{block_on, connection::Builder};

/// Adjusts the keyboard backlight to the ambient light.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show the sensor, keyboard, mode and any problem
    Status {
        /// Print machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Stop changing the brightness, leaving it as it is
    Pause,
    /// Return to automatic control, ending a pause or manual override
    Resume,
    /// Run the background service (normally started by systemd)
    Daemon {
        #[arg(long, hide = true, default_value = "/sys")]
        sysfs: PathBuf,
    },
}

/// systemd is told not to restart after this one: retrying cannot help.
const EXIT_CONFIG: u8 = 78;

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Daemon { sysfs } => match Config::load() {
            Ok(config) => daemon::run(config, &sysfs),
            Err(error) => {
                eprintln!("error: {error}");
                return ExitCode::from(EXIT_CONFIG);
            }
        },
        Command::Status { json } => request("Status").and_then(|text| {
            if json {
                println!("{text}");
                return Ok(());
            }
            let status: Status =
                serde_json::from_str(&text).map_err(|error| format!("bad reply: {error}"))?;
            print!("{status}");
            Ok(())
        }),
        Command::Pause => request("Pause").map(drop),
        Command::Resume => request("Resume").map(drop),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Calls the running service. Returns the reply text, empty if there is none.
fn request(method: &str) -> Result<String, String> {
    let reply = block_on(async {
        let bus = Builder::session()
            .method_timeout(Duration::from_secs(25))
            .build()
            .await?;
        let interface = format!("{BUS_NAME}1");
        bus.call_method(Some(BUS_NAME), OBJECT_PATH, Some(interface), method, &())
            .await
    });
    match reply {
        Ok(reply) if reply.body().is_empty() => Ok(String::new()),
        Ok(reply) => reply
            .body()
            .deserialize()
            .map_err(|error| format!("bad reply: {error}")),
        Err(zbus::Error::FDO(error))
            if matches!(
                *error,
                zbus::fdo::Error::ServiceUnknown(_) | zbus::fdo::Error::NameHasNoOwner(_)
            ) =>
        {
            Err(match Config::load() {
                Err(config) => format!("the service is not running: {config}"),
                Ok(_) => "the service is not running; start it with \
                          `systemctl --user start autokeylight.service` or see \
                          `journalctl --user -u autokeylight.service`"
                    .into(),
            })
        }
        Err(error) => Err(error.to_string()),
    }
}
