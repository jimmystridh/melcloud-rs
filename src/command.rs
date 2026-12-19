use crate::{
    Equipment, Error::Invalid, Horizontal, Mode, Result, Status, Ventilation, Vertical, WaterMode,
    ZoneMode,
};
use serde_json::{Value, json};

/// Changes in one batch are validated together and sent in one request.
/// When a field is repeated the last value wins.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum Change {
    Power(bool),
    /// Zero selects automatic speed on supported air-to-air units.
    Fan(u8),
    Mode(Mode),
    Temperature(f64),
    Horizontal(Horizontal),
    Vertical(Vertical),
    WaterMode(WaterMode),
    Tank(f64),
    /// One-based zone number.
    Zone(u8, ZoneChange),
    Ventilation(Ventilation),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ZoneChange {
    Mode(ZoneMode),
    Temperature(f64),
    HeatFlow(f64),
    CoolFlow(f64),
    /// Select heat or cool flow using the resulting zone mode.
    Flow(f64),
}

fn require(condition: bool, message: &'static str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(Invalid(message))
    }
}

pub(crate) fn patch(status: &Status, state: &Value, changes: &[Change]) -> Result<Value> {
    require(!changes.is_empty(), "empty update")?;
    let mut fields = json!({"HasPendingCommand":true});
    let mut flags = if status.pending {
        state["EffectiveFlags"].as_u64().unwrap_or_default()
    } else {
        0
    };
    let round = |value: f64| {
        let n = status.info.round_temperature(value);
        require(n.is_finite(), "temperature must be finite")?;
        Ok::<_, crate::Error>(n)
    };
    for &change in changes {
        let (key, value, flag) = match (change, &status.equipment) {
            (Change::Power(on), _) => {
                require(state["ProhibitPower"] != true, "power is locked")?;
                ("Power", json!(on), 1)
            }
            (Change::Fan(speed), equipment) => {
                let allowed = match equipment {
                    Equipment::AirToAir(a) => a.fans.contains(&speed),
                    Equipment::Ventilator(v) => v.fans.contains(&speed),
                    _ => false,
                };
                require(allowed, "unsupported fan speed")?;
                ("SetFanSpeed", json!(speed), 8)
            }
            (Change::Mode(mode), Equipment::AirToAir(a)) => {
                require(
                    a.modes.contains(&mode) && state["ProhibitOperationMode"] != true,
                    "unsupported or locked operation mode",
                )?;
                ("OperationMode", json!(mode as u8), 2)
            }
            (Change::Temperature(t), Equipment::AirToAir(a)) => {
                let mode = changes
                    .iter()
                    .rev()
                    .find_map(|c| match c {
                        Change::Mode(m) => Some(*m),
                        _ => None,
                    })
                    .or(a.mode)
                    .ok_or(Invalid("unknown operation mode"))?;
                let limits = a.limits(mode);
                let target = round(t)?;
                require(
                    state["ProhibitSetTemperature"] != true
                        && (limits.min..=limits.max).contains(&target),
                    "target is locked or outside mode limits",
                )?;
                ("SetTemperature", json!(target), 4)
            }
            (Change::Horizontal(h), Equipment::AirToAir(a)) => {
                require(
                    a.horizontal_positions.contains(&h),
                    "unsupported horizontal vane position",
                )?;
                ("VaneHorizontal", json!(h as u8), 0x100)
            }
            (Change::Vertical(v), Equipment::AirToAir(a)) => {
                require(
                    a.vertical_positions.contains(&v),
                    "unsupported vertical vane position",
                )?;
                ("VaneVertical", json!(v as u8), 0x10)
            }
            (Change::WaterMode(mode), Equipment::AirToWater(_)) => {
                require(state["ProhibitHotWater"] != true, "hot water is locked")?;
                (
                    "ForcedHotWaterMode",
                    json!(mode == WaterMode::ForceHotWater),
                    0x10000,
                )
            }
            (Change::Tank(t), Equipment::AirToWater(w)) => {
                let target = round(t)?;
                require(
                    state["ProhibitHotWater"] != true
                        && target >= w.min_tank
                        && w.max_tank.is_some_and(|max| target <= max),
                    "tank target is locked or outside tank limits",
                )?;
                ("SetTankWaterTemperature", json!(target), 0x1_0000_0000_0020)
            }
            (Change::Zone(n, setting), Equipment::AirToWater(w)) => {
                let zone = w
                    .zones
                    .iter()
                    .find(|z| z.number == n)
                    .ok_or(Invalid("unknown zone"))?;
                require(!zone.prohibited, "zone is locked")?;
                let setting = if let ZoneChange::Flow(t) = setting {
                    let mode = changes
                        .iter()
                        .rev()
                        .find_map(|c| match c {
                            Change::Zone(i, ZoneChange::Mode(m)) if *i == n => Some(*m),
                            _ => None,
                        })
                        .or(zone.mode)
                        .ok_or(Invalid("unknown zone mode"))?;
                    if mode.cooling() {
                        ZoneChange::CoolFlow(t)
                    } else {
                        ZoneChange::HeatFlow(t)
                    }
                } else {
                    setting
                };
                let (name, value, mask) = match setting {
                    ZoneChange::Mode(m) => {
                        require(zone.modes.contains(&m), "unsupported zone mode")?;
                        ("OperationMode", json!(m as u8), if n == 1 { 8 } else { 16 })
                    }
                    ZoneChange::Temperature(t) => (
                        "SetTemperature",
                        json!(round(t)?),
                        if n == 1 { 0x2_0000_0080 } else { 0x8_0000_0200 },
                    ),
                    ZoneChange::HeatFlow(t) | ZoneChange::CoolFlow(t) => {
                        let cooling = matches!(setting, ZoneChange::CoolFlow(_));
                        require(
                            zone.modes.iter().any(|mode| mode.cooling() == cooling),
                            "unsupported flow mode",
                        )?;
                        let key = if cooling {
                            "SetCoolFlowTemperature"
                        } else {
                            "SetHeatFlowTemperature"
                        };
                        (key, json!(round(t)?), 0x1_0000_0000_0000)
                    }
                    ZoneChange::Flow(_) => unreachable!(),
                };
                fields[format!("{name}Zone{n}")] = value;
                flags |= mask;
                continue;
            }
            (Change::Ventilation(m), Equipment::Ventilator(v)) => {
                require(v.modes.contains(&m), "unsupported ventilation mode")?;
                ("VentilationMode", json!(m as u8), 4)
            }
            _ => return Err(Invalid("setting does not apply to this device type")),
        };
        fields[key] = value;
        flags |= flag;
    }
    fields["EffectiveFlags"] = json!(flags);
    Ok(fields)
}
