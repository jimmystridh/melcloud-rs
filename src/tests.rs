use std::time::Duration;

use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, header, method, path, query_param},
};

use super::*;

fn entry(kind: Kind) -> Value {
    json!({
        "DeviceID":7,"BuildingID":8,"DeviceName":"Test","AccessLevel":4,
        "Device":{"DeviceType":kind as u8,"TemperatureIncrement":0.5,
        "CanHeat":true,"CanCool":true,"CanDry":true,"ModelSupportsAuto":true,
        "MinTempCoolDry":16,"ModelSupportsVaneHorizontal":true,"ModelSupportsVaneVertical":true,
        "SwingFunction":true,"HasAutomaticFanSpeed":true,"CurrentEnergyConsumed":1800,
        "HasEnergyConsumedMeter":true,"WifiSignalStrength":-50}
    })
}

fn state(kind: Kind) -> Value {
    json!({"DeviceID":7,"DeviceType":kind as u8,"Power":true,"OperationMode":1,
    "NumberOfFanSpeeds":5,"SetFanSpeed":1,"SetTemperature":20.0,"RoomTemperature":19.,
    "EffectiveFlags":32768,"LastCommunication":"2026-01-02T03:04:05.123","ExtraField":42})
}

fn parse(conf: &Value, s: &Value) -> Status {
    let info = Info::parse(conf, TemperatureUnit::Celsius).unwrap();
    Status::parse(info, conf, s, None).unwrap()
}

#[test]
fn ata_capabilities_and_all_flags() {
    let s = state(Kind::AirToAir);
    let status = parse(&entry(Kind::AirToAir), &s);
    assert_eq!(
        status.last_seen.unwrap().to_rfc3339(),
        "2026-01-02T03:04:05.123+00:00"
    );
    assert_eq!(status.total_kwh, Some(1.8));
    let Equipment::AirToAir(a) = &status.equipment else {
        panic!()
    };
    assert_eq!(a.fans, [0, 1, 2, 3, 4, 5]);
    assert_eq!(a.modes.len(), 5);
    assert_eq!(a.horizontal_positions.len(), 8);
    assert_eq!(a.vertical_positions.len(), 7);
    let changes = [
        Change::Power(false),
        Change::Temperature(22.25),
        Change::Mode(Mode::Cool),
        Change::Fan(0),
        Change::Horizontal(Horizontal::Swing),
        Change::Vertical(Vertical::Swing),
    ];
    let patch = command::patch(&status, &s, &changes).unwrap();
    assert_eq!(
        patch,
        json!({"Power":false,"SetTemperature":22.5,"OperationMode":3,"SetFanSpeed":0,
        "VaneHorizontal":12,"VaneVertical":7,"HasPendingCommand":true,"EffectiveFlags":287})
    );
}

#[test]
fn rejects_hidden_locked_incompatible_and_out_of_range_changes() {
    let mut conf = entry(Kind::AirToAir);
    conf["HideVaneControls"] = json!(true);
    let mut s = state(Kind::AirToAir);
    s["ProhibitPower"] = json!(true);
    let status = parse(&conf, &s);
    for change in [
        Change::Power(false),
        Change::Fan(6),
        Change::Temperature(f64::NAN),
        Change::Temperature(35.),
        Change::Tank(45.),
        Change::Horizontal(Horizontal::One),
        Change::Vertical(Vertical::Auto),
    ] {
        assert!(command::patch(&status, &s, &[change]).is_err());
    }
    assert!(command::patch(&status, &s, &[Change::Temperature(12.)]).is_ok());
    assert!(
        command::patch(
            &status,
            &s,
            &[Change::Temperature(12.), Change::Mode(Mode::Cool)]
        )
        .is_err()
    );
    assert!(command::patch(&status, &s, &[]).is_err());
}

#[test]
fn zero_meter_glitch_and_unknown_mode() {
    let mut conf = entry(Kind::AirToAir);
    conf["Device"]["CurrentEnergyConsumed"] = json!(0);
    let mut s = state(Kind::AirToAir);
    s["OperationMode"] = json!(200);
    let info = Info::parse(&conf, TemperatureUnit::Fahrenheit).unwrap();
    let status = Status::parse(info, &conf, &s, Some(10.5)).unwrap();
    assert_eq!(status.total_kwh, Some(10.5));
    let Equipment::AirToAir(a) = status.equipment else {
        panic!()
    };
    assert_eq!(a.mode, None);
}

#[test]
fn thermostat_zones_and_64_bit_water_flags() {
    let mut conf = entry(Kind::AirToWater);
    conf["Device"] = json!({"DeviceType":1,"CanHeat":true,"CanCool":true,"HasThermostatZone1":true,
        "HasZone2":true,"HasThermostatZone2":true,"MaxTankTemperature":60,
        "FlowTemperatureBoiler":44,"ReturnTemperatureBoiler":32});
    let s = json!({"DeviceID":7,"Power":true,"OperationMode":2,"OperationModeZone1":0,
        "OperationModeZone2":4,"IdleZone1":true,"SetCoolFlowTemperatureZone2":19});
    let status = parse(&conf, &s);
    let Equipment::AirToWater(w) = &status.equipment else {
        panic!()
    };
    assert_eq!(w.boiler_return, Some(32.));
    assert_eq!(w.status, Some(WaterStatus::HeatZones));
    assert_eq!(w.zones[0].status, Some(ZoneStatus::Idle));
    assert_eq!(w.zones[1].status, Some(ZoneStatus::Cool));
    assert_eq!(w.zones[1].flow_target(), Some(19.));
    use ZoneChange::*;
    for (change, key, value, mask) in [
        (
            Change::Tank(52.25),
            "SetTankWaterTemperature",
            json!(52.5),
            0x1_0000_0000_0020u64,
        ),
        (
            Change::WaterMode(WaterMode::ForceHotWater),
            "ForcedHotWaterMode",
            json!(true),
            0x10000,
        ),
        (
            Change::Zone(1, Temperature(19.)),
            "SetTemperatureZone1",
            json!(19.),
            0x2_0000_0080,
        ),
        (
            Change::Zone(2, Temperature(20.)),
            "SetTemperatureZone2",
            json!(20.),
            0x8_0000_0200,
        ),
        (
            Change::Zone(1, Mode(ZoneMode::Curve)),
            "OperationModeZone1",
            json!(2),
            8,
        ),
        (
            Change::Zone(2, Mode(ZoneMode::CoolFlow)),
            "OperationModeZone2",
            json!(4),
            16,
        ),
        (
            Change::Zone(1, Flow(32.)),
            "SetHeatFlowTemperatureZone1",
            json!(32.),
            1 << 48,
        ),
        (
            Change::Zone(2, Flow(18.)),
            "SetCoolFlowTemperatureZone2",
            json!(18.),
            1 << 48,
        ),
    ] {
        let patch = command::patch(&status, &s, &[change]).unwrap();
        assert_eq!(patch[key], value);
        assert_eq!(patch["EffectiveFlags"], mask);
    }
    let changes = [
        Change::Zone(1, Flow(19.)),
        Change::Zone(1, Mode(ZoneMode::CoolFlow)),
    ];
    assert_eq!(
        command::patch(&status, &s, &changes).unwrap()["SetCoolFlowTemperatureZone1"],
        19.
    );
    conf["Device"]["HasZone2"] = json!(false);
    assert!(command::patch(&parse(&conf, &s), &s, &[Change::Zone(2, Temperature(21.))]).is_err());
    assert!(command::patch(&status, &s, &[Change::Tank(61.)]).is_err());
}

#[test]
fn ventilation_sensor_and_maintenance() {
    let mut conf = entry(Kind::Ventilator);
    conf["Device"] = json!({"DeviceType":3,"RoomCO2Level":510,"HasBypassVentilationMode":true,
        "HasAutoVentilationMode":true,"ActualExhaustFanSpeed":0,"ActualSupplyFanSpeed":-1,
        "NightPurgeMode":true,"CoreMaintenanceRequired":true,"ActualVentilationMode":1});
    let mut s = state(Kind::Ventilator);
    s["HasCO2Sensor"] = json!(true);
    let status = parse(&conf, &s);
    let Equipment::Ventilator(v) = &status.equipment else {
        panic!()
    };
    assert_eq!(v.room_co2_ppm, Some(510.));
    assert_eq!(v.actual_mode, Some(Ventilation::Bypass));
    assert_eq!(v.exhaust_fan, Some(0));
    assert_eq!(v.supply_fan, None);
    assert!(v.night_purge && v.core_maintenance_required);
    let patch = command::patch(
        &status,
        &s,
        &[Change::Ventilation(Ventilation::Auto), Change::Fan(2)],
    )
    .unwrap();
    assert_eq!(patch["EffectiveFlags"], 12);
    assert_eq!(patch["VentilationMode"], 2);
    assert!(command::patch(&status, &s, &[Change::Fan(0)]).is_err());
}

#[test]
fn energy_only_counts_final_buckets() {
    let report: Energy =
        serde_json::from_value(json!({"Heating":[4,1],"Cooling":[10],"Auto":[null],
        "Dry":[100],"Fan":[0,1000],"Other":[]}))
        .unwrap();
    assert_eq!(report.today_kwh(), Some(1111.));
    assert_eq!(Energy::default().today_kwh(), None);
}

fn endpoint(verb: &str, route: &str) -> wiremock::MockBuilder {
    Mock::given(method(verb))
        .and(path(route))
        .and(header("X-MitsContextKey", "test-key"))
}

async fn session(server: &MockServer, conf: Value) -> Client {
    Mock::given(method("POST"))
        .and(path("/Login/ClientLogin"))
        .and(body_partial_json(json!({"Email":"test","Password":"fake"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"LoginData":{"ContextKey":"test-key"}})),
        )
        .expect(1)
        .mount(server)
        .await;
    endpoint("GET", "/User/ListDevices")
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([{"Structure":{
                "Devices":[],"Areas":[{"Devices":[conf]}],"Floors":[{"Areas":[{"Devices":[conf]}]}]
            }}])),
        )
        .expect(1)
        .mount(server)
        .await;
    endpoint("GET", "/User/GetUserDetails")
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"UseFahrenheit":true})))
        .expect(1)
        .mount(server)
        .await;
    Client::authenticate(
        &server.uri(),
        "test",
        "fake",
        Options {
            debounce: Duration::from_millis(10),
            ..Options::default()
        },
    )
    .await
    .unwrap()
}

async fn mount_state(server: &MockServer, kind: Kind) {
    endpoint("GET", "/Device/Get")
        .and(query_param("id", "7"))
        .and(query_param("buildingID", "8"))
        .respond_with(ResponseTemplate::new(200).set_body_json(state(kind)))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn discovery_deduplicates_and_cache_is_shared() {
    let server = MockServer::start().await;
    let client = session(&server, entry(Kind::AirToAir)).await;
    mount_state(&server, Kind::AirToAir).await;
    endpoint("POST", "/Device/ListDeviceUnits")
        .and(body_partial_json(json!({"deviceId":7})))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([{"ModelNumber":12,"Model":"ABC"}])),
        )
        .expect(1)
        .mount(&server)
        .await;
    endpoint("POST", "/EnergyCost/Report")
        .and(body_partial_json(json!({"DeviceId":7,"UseCurrency":false})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"Heating":[0,1]})))
        .expect(1)
        .mount(&server)
        .await;
    let devices = client.devices().await.unwrap();
    assert_eq!(devices.len(), 1);
    let another = client.devices().await.unwrap();
    let (a, b) = tokio::join!(devices[0].status(), another[0].status());
    assert!(a.unwrap().power && b.unwrap().power);
    for d in [&devices[0], &another[0]] {
        assert_eq!(d.info().temperature_unit, TemperatureUnit::Fahrenheit);
        assert_eq!(d.units().await.unwrap()[0].model.as_deref(), Some("ABC"));
        assert_eq!(d.energy().await.unwrap().today_kwh(), Some(1.));
        assert_eq!(
            d.preview(&[Change::Fan(0)]).await.unwrap()["EffectiveFlags"],
            8
        );
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 6);
}

#[tokio::test]
async fn concurrent_writes_merge_and_update_cached_state() {
    let server = MockServer::start().await;
    let client = session(&server, entry(Kind::AirToAir)).await;
    mount_state(&server, Kind::AirToAir).await;
    let mut response = state(Kind::AirToAir);
    response["Power"] = json!(false);
    endpoint("POST", "/Device/SetAta")
        .and(body_partial_json(json!({"Power":false,"SetFanSpeed":2,
        "HasPendingCommand":true,"ExtraField":42,"EffectiveFlags":9,"DeviceID":7})))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .expect(1)
        .mount(&server)
        .await;
    let d = client.devices().await.unwrap().remove(0);
    let (a, b) = tokio::join!(d.set(&[Change::Power(false)]), d.set(&[Change::Fan(2)]));
    assert!(!a.unwrap().power && !b.unwrap().power);
    assert!(!d.status().await.unwrap().power);
}

#[tokio::test]
async fn guests_skip_units_and_failed_writes_do_not_mutate_cache() {
    let server = MockServer::start().await;
    let mut conf = entry(Kind::Ventilator);
    conf["AccessLevel"] = json!(3);
    let client = session(&server, conf).await;
    mount_state(&server, Kind::Ventilator).await;
    endpoint("POST", "/Device/SetErv")
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&server)
        .await;
    let d = client.devices().await.unwrap().remove(0);
    assert!(d.units().await.unwrap().is_empty());
    assert!(matches!(
        d.set(&[Change::Power(false)]).await,
        Err(Error::Authentication)
    ));
    assert!(d.status().await.unwrap().power);
}

#[tokio::test]
async fn login_rejection_does_not_expose_credentials() {
    let server = MockServer::start().await;
    Mock::given(path("/Login/ClientLogin"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"LoginData":null,"message":"private"})),
        )
        .mount(&server)
        .await;
    let result = Client::authenticate(&server.uri(), "user", "private", Options::default()).await;
    assert!(matches!(result, Err(Error::Authentication)));
    assert!(Client::from_token("bad\nvalue", Options::default()).is_err());
}

#[tokio::test]
async fn water_writes_keep_pending_flags_and_use_the_correct_endpoint() {
    let server = MockServer::start().await;
    let client = session(&server, entry(Kind::AirToWater)).await;
    let mut s = state(Kind::AirToWater);
    s["HasPendingCommand"] = json!(true);
    endpoint("GET", "/Device/Get")
        .respond_with(ResponseTemplate::new(200).set_body_json(&s))
        .expect(1)
        .mount(&server)
        .await;
    s["ForcedHotWaterMode"] = json!(true);
    endpoint("POST", "/Device/SetAtw")
        .and(body_partial_json(
            json!({"ForcedHotWaterMode":true,"EffectiveFlags":98304}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(s))
        .expect(1)
        .mount(&server)
        .await;
    let d = client.devices().await.unwrap().remove(0);
    let status = d
        .set(&[Change::WaterMode(WaterMode::ForceHotWater)])
        .await
        .unwrap();
    let Equipment::AirToWater(w) = status.equipment else {
        panic!()
    };
    assert_eq!(w.mode, WaterMode::ForceHotWater);
}

#[test]
fn wrong_device_or_missing_power_is_rejected() {
    let conf = entry(Kind::AirToAir);
    let info = Info::parse(&conf, TemperatureUnit::Celsius).unwrap();
    for bad in [
        json!({"DeviceID":7}),
        json!({"DeviceID":8,"Power":true}),
        state(Kind::Ventilator),
    ] {
        assert!(Status::parse(info.clone(), &conf, &bad, None).is_err());
    }
}
