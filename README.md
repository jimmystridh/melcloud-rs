# melcloud

[![CI](https://github.com/jimmystridh/melcloud-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/jimmystridh/melcloud-rs/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/melcloud.svg)](https://crates.io/crates/melcloud)
[![docs.rs](https://docs.rs/melcloud/badge.svg)](https://docs.rs/melcloud)

An unofficial async Rust client and JSON CLI for Mitsubishi Electric's classic MELCloud service. Discover devices, read temperatures and energy use, and preview or send control changes. Requires a MELCloud account and internet access. MELCloud Home uses a different service.

## Quick start

```sh
cargo install melcloud --locked
```

Set `MELCLOUD_USERNAME` and `MELCLOUD_PASSWORD` in your environment or put them in a private `.env` in the current directory. Exported variables take precedence. The CLI keeps sessions in memory. Keep credentials, session keys and device identifiers out of logs and issue reports.

```dotenv
MELCLOUD_USERNAME=you@example.com
MELCLOUD_PASSWORD=
```

```sh
melcloud list
melcloud status --energy --units
```

For multiple devices, add `--device ID` using an ID from `list`. Status includes capabilities, selected settings, sensor readings, power, last contact in UTC, Wi-Fi signal, faults and pending commands. The optional flags add the energy report and connected unit details. Guests skip the unit lookup.

## Controls

**The CLI previews changes by default.** Each example below only reads the device and prints the proposed fields. Replace 12345 with your device ID.

```sh
melcloud --device 12345 set --mode heat --temperature 21.5 --fan 0
melcloud --device 12345 set --horizontal split --vertical swing
melcloud --device 12345 set --zone 1 --zone-mode heat-flow --flow 35
melcloud --device 12345 set --water-mode auto --tank 50
melcloud --device 12345 set --ventilation recovery --fan 2
```

Add **both** `--device ID` and `--apply` to send a real command. Run `melcloud set --help` for all options. Power is available on every family with `--power on` or `--power off`. A successful response acknowledges the cloud request. The physical unit may take another polling cycle to respond.

| Equipment | Readings and controls |
| --- | --- |
| Air-to-air | Room and outdoor temperature, target, standby, demand, heat, cool, dry, fan-only and automatic heat/cool, configured and actual fan, horizontal and vertical vanes, swing and split |
| Air-to-water | Tank and outdoor temperature, forced hot water, boiler flow and return, mixing tank, holiday and operating status, one or two thermostat zones with modes, room targets and separate heating and cooling flow targets |
| Energy recovery ventilator | Room, outdoor and supply temperatures, recovery, bypass, automatic ventilation, supply and exhaust fan speeds, CO₂, core and filter maintenance, night purge and presets |

The available settings depend on the model. For air-to-air units, fan setting 0 means automatic. A measured speed of 0 means stopped. Horizontal positions run from one (left) to five (right). Horizontal swing can also enable vertical swing on some models. Temperature targets round to the device increment. Check the reported unit, supported modes and limits before applying settings.

## Rust library

Rust 1.89 or newer. Disable the default `cli` feature to omit Clap and dotenvy.

```toml
[dependencies]
melcloud = { version = "0.1", default-features = false }
tokio = { version = "1", features = ["macros", "rt"] }
```

```rust
use melcloud::{Change, Client, Equipment, Mode};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::login(
        &std::env::var("MELCLOUD_USERNAME")?,
        &std::env::var("MELCLOUD_PASSWORD")?,
    ).await?;

    for device in client.devices().await? {
        let status = device.status().await?;
        if let Equipment::AirToAir(pump) = status.equipment {
            println!("{} room {:?}, target {:?}", device.name(), pump.room, pump.target);
            let changes = [Change::Mode(Mode::Heat), Change::Temperature(21.5)];
            println!("Preview {}", device.preview(&changes).await?);
        }
    }
    Ok(())
}
```

- Use `device.set(&changes).await?` to send a batch. Concurrent writes to a device share a one-second debounce window, validation and result. The last value for each field wins. Dropping an enqueued future does not cancel the write.
- Reuse one `Client` across tasks. Clones share discovery, unit metadata, device state and energy caches. Successful polls have a minimum interval of 60 seconds per client. Separate CLI invocations have independent caches, so allow at least a minute between polls.
- `Client::login_with` and `Client::from_token` accept `Options` for longer cache intervals or a custom debounce. Treat `client.token()` as a password. Log in again if the session expires.
- `device.energy().await?.today_kwh()` sums the latest daily buckets in MELCloud time. Meter totals are converted from Wh to kWh and may lag. Air-to-air devices retain the previous nonzero reading across transient zeroes.
- `device.properties()` and `device.raw_state()` expose additional device-specific fields. These responses can contain private data.

## Development

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-features
cargo test --locked --no-default-features
```

Tests use synthetic data and a local HTTP server. CI needs no MELCloud credentials. Live verification covered read access and command previews on an air-to-air pump. Hardware writes and the other equipment families were tested with simulated responses.

## License and credits

MIT. Protocol behavior and feature coverage are based on [pymelcloud](https://github.com/vilppuvuorinen/pymelcloud/tree/a0f2a66c755b7c3e5835936fac4bb40a44802b7c) by Vilppu Vuorinen and contributors. See [LICENSE](LICENSE). This project is independent of Mitsubishi Electric.
