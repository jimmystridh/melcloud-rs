use std::{collections::HashMap, env, path::Path, process::ExitCode};

use clap::{Args, Parser, Subcommand};
use melcloud::{
    Change, Client, Horizontal, Mode, Ventilation, Vertical, WaterMode, ZoneChange, ZoneMode,
};
use serde_json::json;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Device ID from list. Optional for reads on single-device accounts.
    #[arg(long, global = true)]
    device: Option<u64>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Discover devices and show their IDs.
    List,
    /// Read settings, capabilities and telemetry.
    Status {
        /// Include recent consumption and today's kWh.
        #[arg(long)]
        energy: bool,
        /// Include connected model and serial information.
        #[arg(long)]
        units: bool,
    },
    /// Preview a batch of changes. Requires --apply and --device to send.
    Set(Settings),
}

#[derive(Args, Default)]
struct Settings {
    /// Send commands to the specified device.
    #[arg(long)]
    apply: bool,
    #[arg(long, value_parser=["on","off"])]
    power: Option<String>,
    /// Fan speed number (0 for automatic on supported air-to-air units).
    #[arg(long)]
    fan: Option<u8>,
    #[arg(long)]
    mode: Option<Mode>,
    #[arg(long)]
    temperature: Option<f64>,
    #[arg(long)]
    horizontal: Option<Horizontal>,
    #[arg(long)]
    vertical: Option<Vertical>,
    #[arg(long)]
    water_mode: Option<WaterMode>,
    /// Tank temperature.
    #[arg(long)]
    tank: Option<f64>,
    #[arg(long,value_parser=clap::value_parser!(u8).range(1..=2))]
    zone: Option<u8>,
    #[arg(long, requires = "zone")]
    zone_mode: Option<ZoneMode>,
    #[arg(long, requires = "zone")]
    zone_temperature: Option<f64>,
    #[arg(long,requires="zone",conflicts_with_all=["heat_flow","cool_flow"])]
    flow: Option<f64>,
    #[arg(long, requires = "zone")]
    heat_flow: Option<f64>,
    #[arg(long, requires = "zone")]
    cool_flow: Option<f64>,
    #[arg(long)]
    ventilation: Option<Ventilation>,
}

impl Settings {
    fn changes(&self) -> Vec<Change> {
        let mut changes: Vec<_> = [
            self.power.as_deref().map(|p| Change::Power(p == "on")),
            self.fan.map(Change::Fan),
            self.mode.map(Change::Mode),
            self.temperature.map(Change::Temperature),
            self.horizontal.map(Change::Horizontal),
            self.vertical.map(Change::Vertical),
            self.water_mode.map(Change::WaterMode),
            self.tank.map(Change::Tank),
            self.ventilation.map(Change::Ventilation),
        ]
        .into_iter()
        .flatten()
        .collect();
        if let Some(zone) = self.zone {
            changes.extend(
                [
                    self.zone_mode.map(ZoneChange::Mode),
                    self.zone_temperature.map(ZoneChange::Temperature),
                    self.flow.map(ZoneChange::Flow),
                    self.heat_flow.map(ZoneChange::HeatFlow),
                    self.cool_flow.map(ZoneChange::CoolFlow),
                ]
                .into_iter()
                .flatten()
                .map(|c| Change::Zone(zone, c)),
            );
        }
        changes
    }
}

type CliResult<T> = Result<T, Box<dyn std::error::Error>>;

fn credentials() -> CliResult<(String, String)> {
    let path = Path::new(".env");
    let file: HashMap<_, _> = if path.try_exists()? {
        dotenvy::from_path_iter(path)
            .map_err(|_| "cannot open .env")?
            .collect::<Result<_, _>>()
            .map_err(|_| "cannot parse .env")?
    } else {
        HashMap::new()
    };
    let get = |key: &str| {
        env::var(key)
            .ok()
            .or_else(|| file.get(key).cloned())
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("set {key} in the environment or .env"))
    };
    Ok((get("MELCLOUD_USERNAME")?, get("MELCLOUD_PASSWORD")?))
}

async fn run(cli: Cli) -> CliResult<()> {
    if let Command::Set(settings) = &cli.command {
        if settings.apply && cli.device.is_none() {
            return Err("--apply requires --device ID".into());
        }
        if settings.changes().is_empty() {
            return Err("provide at least one setting".into());
        }
    }
    let (user, password) = credentials()?;
    let client = Client::login(&user, &password).await?;
    let mut devices = client.devices().await?;
    if let Some(id) = cli.device {
        devices.retain(|d| d.id() == id);
    }
    if devices.is_empty() {
        return Err("no matching devices".into());
    }
    if matches!(cli.command, Command::List) {
        let list: Vec<_> = devices
            .iter()
            .map(|d| json!({"id":d.id(),"name":d.name(),"kind":d.info().kind}))
            .collect();
        println!("{}", serde_json::to_string_pretty(&list)?);
        return Ok(());
    }
    let [device] = devices.as_slice() else {
        return Err("select one device with --device ID".into());
    };
    let output = match cli.command {
        Command::List => unreachable!(),
        Command::Status { energy, units } => {
            let mut status = serde_json::to_value(device.status().await?)?;
            if energy {
                let report = device.energy().await?;
                status["today_kwh"] = json!(report.today_kwh());
                status["energy"] = json!(report);
            }
            if units {
                status["units"] = json!(device.units().await?);
            }
            status
        }
        Command::Set(settings) => {
            let changes = settings.changes();
            if settings.apply {
                json!(device.set(&changes).await?)
            } else {
                json!({"preview":device.preview(&changes).await?,"applied":false})
            }
        }
    };
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run(Cli::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("melcloud: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_by_default() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
        let cli = Cli::parse_from(["melcloud", "set", "--power", "off", "--fan", "0"]);
        let Command::Set(s) = cli.command else {
            panic!()
        };
        assert!(!s.apply);
        assert_eq!(s.changes(), [Change::Power(false), Change::Fan(0)]);
        assert!(Cli::try_parse_from(["melcloud", "set", "--flow", "25"]).is_err());
    }

    #[tokio::test]
    async fn apply_needs_device_before_login() {
        let cli = Cli::parse_from(["melcloud", "set", "--power", "off", "--apply"]);
        assert_eq!(
            run(cli).await.unwrap_err().to_string(),
            "--apply requires --device ID"
        );
    }
}
