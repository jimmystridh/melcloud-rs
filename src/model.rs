use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

macro_rules! codes {
    ($name:ident { $($variant:ident = $code:literal),+ }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
        #[serde(rename_all = "snake_case")]
        #[cfg_attr(feature="cli", derive(clap::ValueEnum))]
        #[repr(u8)]
        pub enum $name { $($variant = $code),+ }

        impl $name {
            fn parse(value: &Value) -> Option<Self> {
                match value.as_u64()? { $($code => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

codes!(Kind { AirToAir = 0, AirToWater = 1, Ventilator = 3 });
codes!(Mode { Heat = 1, Dry = 2, Cool = 3, FanOnly = 7, HeatCool = 8 });
codes!(Horizontal { Auto = 0, One = 1, Two = 2, Three = 3, Four = 4, Five = 5, Split = 8, Swing = 12 });
codes!(Vertical { Auto = 0, One = 1, Two = 2, Three = 3, Four = 4, Five = 5, Swing = 7 });
codes!(WaterStatus { Idle = 0, HeatWater = 1, HeatZones = 2, Cool = 3, Defrost = 4, Standby = 5, Legionella = 6 });
codes!(ZoneMode { HeatThermostat = 0, HeatFlow = 1, Curve = 2, CoolThermostat = 3, CoolFlow = 4 });
codes!(Ventilation { Recovery = 0, Bypass = 1, Auto = 2 });

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum WaterMode {
    Auto,
    ForceHotWater,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum TemperatureUnit {
    Celsius,
    Fahrenheit,
}

/// A device as listed by MELCloud. Contains hardware identifiers.
#[derive(Clone, Debug, Serialize)]
pub struct Info {
    pub id: u64,
    pub building_id: u64,
    pub name: String,
    pub kind: Kind,
    pub mac: Option<String>,
    pub serial: Option<String>,
    pub access_level: Option<u64>,
    pub temperature_unit: TemperatureUnit,
    pub increment: f64,
}

impl Info {
    pub(crate) fn parse(entry: &Value, temperature_unit: TemperatureUnit) -> Option<Self> {
        let d = &entry["Device"];
        Some(Self {
            id: entry["DeviceID"].as_u64()?,
            building_id: entry["BuildingID"].as_u64()?,
            name: text(&entry["DeviceName"]).unwrap_or_default(),
            kind: Kind::parse(&d["DeviceType"])?,
            mac: text(&entry["MacAddress"]),
            serial: text(&entry["SerialNumber"]),
            access_level: entry["AccessLevel"].as_u64(),
            temperature_unit,
            increment: d["TemperatureIncrement"]
                .as_f64()
                .filter(|v| *v > 0.)
                .unwrap_or(0.5),
        })
    }

    /// Nearest device increment, with ties rounded away from zero.
    pub fn round_temperature(&self, value: f64) -> f64 {
        (value / self.increment).round() * self.increment
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all(deserialize = "PascalCase"))]
pub struct Unit {
    pub model_number: Option<Value>,
    pub model: Option<String>,
    pub serial_number: Option<String>,
    pub is_indoor: Option<bool>,
}

/// Common telemetry. Missing measurements are distinct from zero.
#[derive(Clone, Debug, Serialize)]
pub struct Status {
    pub info: Info,
    pub last_seen: Option<DateTime<Utc>>,
    pub power: bool,
    pub offline: bool,
    pub pending: bool,
    pub wifi_dbm: Option<i64>,
    pub has_error: bool,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub has_energy_meter: bool,
    pub total_kwh: Option<f64>,
    pub presets: Vec<Value>,
    pub equipment: Equipment,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Equipment {
    AirToAir(AirToAir),
    AirToWater(AirToWater),
    Ventilator(Ventilator),
}

#[derive(Clone, Debug, Serialize)]
pub struct AirToAir {
    pub room: Option<f64>,
    pub outdoor: Option<f64>,
    pub target: Option<f64>,
    pub mode: Option<Mode>,
    pub modes: Vec<Mode>,
    /// Zero means automatic for the selected fan speed.
    pub fan: Option<u8>,
    pub fans: Vec<u8>,
    /// Zero means stopped for the measured fan speed.
    pub actual_fan: Option<u8>,
    pub horizontal: Option<Horizontal>,
    pub horizontal_positions: Vec<Horizontal>,
    pub vertical: Option<Vertical>,
    pub vertical_positions: Vec<Vertical>,
    pub standby: bool,
    pub demand_percent: Option<f64>,
    pub default_heat: Option<f64>,
    pub default_cool: Option<f64>,
    pub heat_limits: Limits,
    pub cool_dry_limits: Limits,
    pub auto_limits: Limits,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Limits {
    pub min: f64,
    pub max: f64,
}

impl AirToAir {
    /// Set point range for a proposed mode, including simultaneous changes.
    pub fn limits(&self, mode: Mode) -> Limits {
        match mode {
            Mode::Cool | Mode::Dry => self.cool_dry_limits,
            Mode::HeatCool => self.auto_limits,
            _ => self.heat_limits,
        }
    }

    fn parse(entry: &Value, s: &Value) -> Self {
        let d = &entry["Device"];
        let limits = |suffix: &str| Limits {
            min: d[format!("MinTemp{suffix}")].as_f64().unwrap_or(10.),
            max: d[format!("MaxTemp{suffix}")].as_f64().unwrap_or(31.),
        };
        let mut modes = vec![Mode::FanOnly];
        for (mode, key) in [
            (Mode::Heat, "CanHeat"),
            (Mode::Dry, "CanDry"),
            (Mode::Cool, "CanCool"),
            (Mode::HeatCool, "ModelSupportsAuto"),
        ] {
            if d[key] == true
                && !(mode == Mode::Dry
                    && (entry["HideDryModeControl"] == true || s["HideDryModeControl"] == true))
                && !(mode == Mode::Cool && d["CoolingDisabled"] == true)
            {
                modes.push(mode);
            }
        }
        let visible = entry["HideVaneControls"] != true && s["HideVaneControls"] != true;
        let swing = d["SwingFunction"] == true;
        let mut horizontal_positions = Vec::new();
        if visible && d["ModelSupportsVaneHorizontal"] == true {
            use Horizontal::*;
            horizontal_positions.extend([Auto, One, Two, Three, Four, Five, Split]);
            if swing {
                horizontal_positions.push(Swing);
            }
        }
        let mut vertical_positions = Vec::new();
        if visible && d["ModelSupportsVaneVertical"] == true {
            use Vertical::*;
            vertical_positions.extend([Auto, One, Two, Three, Four, Five]);
            if swing {
                vertical_positions.push(Swing);
            }
        }
        Self {
            room: s["RoomTemperature"].as_f64(),
            outdoor: d["OutdoorTemperature"]
                .as_f64()
                .filter(|_| d["HasOutdoorTemperature"] != false),
            target: s["SetTemperature"].as_f64(),
            mode: Mode::parse(&s["OperationMode"]),
            modes,
            fan: speed(&s["SetFanSpeed"]),
            fans: fans(s, d, d["HasAutomaticFanSpeed"] == true),
            actual_fan: speed(&d["ActualFanSpeed"]),
            horizontal: Horizontal::parse(&s["VaneHorizontal"]),
            horizontal_positions,
            vertical: Vertical::parse(&s["VaneVertical"]),
            vertical_positions,
            standby: s["InStandbyMode"] == true,
            demand_percent: s["DemandPercentage"].as_f64(),
            default_heat: s["DefaultHeatingSetTemperature"].as_f64(),
            default_cool: s["DefaultCoolingSetTemperature"].as_f64(),
            heat_limits: limits("Heat"),
            cool_dry_limits: limits("CoolDry"),
            auto_limits: limits("Automatic"),
        }
    }
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}
fn speed(v: &Value) -> Option<u8> {
    v.as_u64()?.try_into().ok()
}
fn fans(s: &Value, d: &Value, auto: bool) -> Vec<u8> {
    let count = speed(&s["NumberOfFanSpeeds"])
        .or_else(|| speed(&d["NumberOfFanSpeeds"]))
        .unwrap_or_default();
    (u8::from(!auto)..=count).collect()
}

#[derive(Clone, Debug, Serialize)]
pub struct AirToWater {
    pub tank: Option<f64>,
    pub target_tank: Option<f64>,
    pub min_tank: f64,
    pub max_tank: Option<f64>,
    pub outdoor: Option<f64>,
    pub boiler_flow: Option<f64>,
    pub boiler_return: Option<f64>,
    pub mixing_tank: Option<f64>,
    pub status: Option<WaterStatus>,
    pub mode: WaterMode,
    pub holiday: bool,
    pub zones: Vec<Zone>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneStatus {
    Heat,
    Cool,
    Idle,
}

#[derive(Clone, Debug, Serialize)]
pub struct Zone {
    pub number: u8,
    pub name: String,
    pub prohibited: bool,
    pub status: Option<ZoneStatus>,
    pub mode: Option<ZoneMode>,
    pub modes: Vec<ZoneMode>,
    pub room: Option<f64>,
    pub target: Option<f64>,
    pub flow: Option<f64>,
    pub return_temperature: Option<f64>,
    pub heat_flow_target: Option<f64>,
    pub cool_flow_target: Option<f64>,
}

impl ZoneMode {
    pub fn cooling(self) -> bool {
        matches!(self, Self::CoolThermostat | Self::CoolFlow)
    }
}

impl Zone {
    pub fn flow_target(&self) -> Option<f64> {
        if self.mode?.cooling() {
            self.cool_flow_target
        } else {
            self.heat_flow_target
        }
    }

    fn parse(entry: &Value, s: &Value, number: u8) -> Option<Self> {
        let d = &entry["Device"];
        if d[format!("HasThermostatZone{number}")] != true || (number == 2 && d["HasZone2"] != true)
        {
            return None;
        }
        let field = |key: &str| &s[format!("{key}Zone{number}")];
        let mode = ZoneMode::parse(field("OperationMode"));
        let status = if field("Idle") == true {
            Some(ZoneStatus::Idle)
        } else {
            mode.map(|m| {
                if m.cooling() {
                    ZoneStatus::Cool
                } else {
                    ZoneStatus::Heat
                }
            })
        };
        let mut modes = Vec::new();
        if d["CanHeat"] == true {
            modes.extend([
                ZoneMode::HeatThermostat,
                ZoneMode::HeatFlow,
                ZoneMode::Curve,
            ]);
        }
        if d["CanCool"] == true {
            modes.extend([ZoneMode::CoolThermostat, ZoneMode::CoolFlow]);
        }
        Some(Self {
            number,
            mode,
            modes,
            status,
            name: text(&entry[format!("Zone{number}Name")])
                .unwrap_or_else(|| format!("Zone {number}")),
            prohibited: field("Prohibit") == true,
            room: field("RoomTemperature").as_f64(),
            target: field("SetTemperature").as_f64(),
            flow: d["FlowTemperature"].as_f64(),
            return_temperature: d["ReturnTemperature"].as_f64(),
            heat_flow_target: field("SetHeatFlowTemperature").as_f64(),
            cool_flow_target: field("SetCoolFlowTemperature").as_f64(),
        })
    }
}

impl AirToWater {
    pub const MODES: [WaterMode; 2] = [WaterMode::Auto, WaterMode::ForceHotWater];

    fn parse(entry: &Value, s: &Value) -> Self {
        let d = &entry["Device"];
        Self {
            tank: s["TankWaterTemperature"].as_f64(),
            target_tank: s["SetTankWaterTemperature"].as_f64(),
            min_tank: 40.,
            max_tank: d["MaxTankTemperature"].as_f64(),
            outdoor: s["OutdoorTemperature"].as_f64(),
            boiler_flow: d["FlowTemperatureBoiler"].as_f64(),
            boiler_return: d["ReturnTemperatureBoiler"].as_f64(),
            mixing_tank: d["MixingTankWaterTemperature"].as_f64(),
            status: WaterStatus::parse(&s["OperationMode"]),
            mode: if s["ForcedHotWaterMode"] == true {
                WaterMode::ForceHotWater
            } else {
                WaterMode::Auto
            },
            holiday: s["HolidayMode"] == true,
            zones: (1..=2).filter_map(|n| Zone::parse(entry, s, n)).collect(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Ventilator {
    pub room: Option<f64>,
    pub outdoor: Option<f64>,
    pub supply: Option<f64>,
    pub mode: Option<Ventilation>,
    pub modes: Vec<Ventilation>,
    pub actual_mode: Option<Ventilation>,
    pub fan: Option<u8>,
    pub fans: Vec<u8>,
    pub supply_fan: Option<u8>,
    pub exhaust_fan: Option<u8>,
    pub core_maintenance_required: bool,
    pub filter_maintenance_required: bool,
    pub night_purge: bool,
    pub room_co2_ppm: Option<f64>,
}

impl Ventilator {
    fn parse(d: &Value, s: &Value) -> Self {
        let mut modes = vec![Ventilation::Recovery];
        if d["HasBypassVentilationMode"] == true {
            modes.push(Ventilation::Bypass);
        }
        if d["HasAutoVentilationMode"] == true {
            modes.push(Ventilation::Auto);
        }
        Self {
            room: s["RoomTemperature"].as_f64(),
            outdoor: s["OutdoorTemperature"].as_f64(),
            supply: s["SupplyTemperature"].as_f64(),
            mode: Ventilation::parse(&s["VentilationMode"]),
            modes,
            actual_mode: Ventilation::parse(&d["ActualVentilationMode"]),
            fan: speed(&s["SetFanSpeed"]),
            fans: fans(s, d, false),
            supply_fan: speed(&d["ActualSupplyFanSpeed"]),
            exhaust_fan: speed(&d["ActualExhaustFanSpeed"]),
            core_maintenance_required: d["CoreMaintenanceRequired"] == true,
            filter_maintenance_required: d["FilterMaintenanceRequired"] == true,
            night_purge: d["NightPurgeMode"] == true,
            room_co2_ppm: d["RoomCO2Level"]
                .as_f64()
                .filter(|_| s["HasCO2Sensor"] == true || d["HasCO2Sensor"] == true),
        }
    }
}

impl Status {
    pub(crate) fn parse(
        info: Info,
        entry: &Value,
        s: &Value,
        previous: Option<f64>,
    ) -> crate::Result<Self> {
        let d = &entry["Device"];
        if s["DeviceID"] != info.id
            || (!s["DeviceType"].is_null() && s["DeviceType"] != info.kind as u8)
        {
            return Err(crate::Error::Response("device identity mismatch"));
        }
        let equipment = match info.kind {
            Kind::AirToAir => Equipment::AirToAir(AirToAir::parse(entry, s)),
            Kind::AirToWater => Equipment::AirToWater(AirToWater::parse(entry, s)),
            Kind::Ventilator => Equipment::Ventilator(Ventilator::parse(d, s)),
        };
        let total_kwh = match (info.kind, d["CurrentEnergyConsumed"].as_f64()) {
            (Kind::AirToWater, _) => None,
            (Kind::AirToAir, Some(0.)) => previous,
            (_, reading) => reading.map(|wh| wh / 1000.),
        };
        let last_seen = s["LastCommunication"].as_str().and_then(|v| {
            v.parse::<DateTime<Utc>>()
                .ok()
                .or_else(|| v.parse::<NaiveDateTime>().ok().map(|dt| dt.and_utc()))
        });
        Ok(Self {
            info,
            last_seen,
            equipment,
            total_kwh,
            power: s["Power"]
                .as_bool()
                .ok_or(crate::Error::Response("missing power state"))?,
            offline: s["Offline"] == true,
            pending: s["HasPendingCommand"] == true,
            wifi_dbm: d["WifiSignalStrength"].as_i64(),
            has_error: s["HasError"] == true || d["HasError"] == true,
            error_code: text(&s["ErrorCode"])
                .or_else(|| s["ErrorCode"].as_i64().map(|n| n.to_string())),
            error_message: text(&s["ErrorMessage"]),
            has_energy_meter: d["HasEnergyConsumedMeter"] == true,
            presets: entry["Presets"].as_array().cloned().unwrap_or_default(),
        })
    }
}

/// Daily kWh buckets, oldest first. The last bucket follows the MELCloud clock.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all(deserialize = "PascalCase"))]
pub struct Energy {
    pub heating: Vec<Option<f64>>,
    pub cooling: Vec<Option<f64>>,
    pub auto: Vec<Option<f64>>,
    pub dry: Vec<Option<f64>>,
    pub fan: Vec<Option<f64>>,
    pub other: Vec<Option<f64>>,
}

impl Energy {
    pub fn today_kwh(&self) -> Option<f64> {
        [
            &self.heating,
            &self.cooling,
            &self.auto,
            &self.dry,
            &self.fan,
            &self.other,
        ]
        .into_iter()
        .filter_map(|v| v.last().copied().flatten())
        .reduce(|a, b| a + b)
    }
}
