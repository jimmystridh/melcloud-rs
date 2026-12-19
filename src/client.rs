use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use jiff::{ToSpan, ZonedDateTime};
use reqwest::{RequestBuilder, header::HeaderValue};
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, oneshot},
    time::{Instant, sleep_until},
};

use crate::{Change, Energy, Error, Info, Kind, Result, Status, TemperatureUnit, Unit, command};

const BASE: &str = "https://app.melcloud.com/Mitsubishi.Wifi.Client";
const MIN_POLL: Duration = Duration::from_secs(60);

/// Intervals for a shared client. Polling is clamped to at least one minute.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub poll_interval: Duration,
    pub config_interval: Duration,
    /// Concurrent writes are merged after this quiet period. Zero disables batching.
    pub debounce: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            poll_interval: MIN_POLL,
            config_interval: MIN_POLL,
            debounce: Duration::from_secs(1),
        }
    }
}

fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("melcloud/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

async fn send(request: RequestBuilder) -> Result<Value> {
    let response = request.send().await?;
    match response.status().as_u16() {
        401 | 403 => Err(Error::Authentication),
        200..=299 => Ok(response.json().await?),
        code => Err(Error::Http(code)),
    }
}

#[derive(Clone)]
struct Entry {
    info: Info,
    config: Arc<Value>,
}

type DeviceKey = (u64, u64);
type Cache<T> = Option<(Instant, T)>;

#[derive(Default)]
struct Discovery {
    entries: Cache<Vec<Entry>>,
    slots: HashMap<DeviceKey, Arc<Slot>>,
}

#[derive(Default)]
struct Slot {
    state: Mutex<Reading>,
    units: Mutex<Option<Vec<Unit>>>,
    energy: Mutex<Cache<Energy>>,
    pending: Mutex<Option<Batch>>,
}

#[derive(Default)]
struct Reading {
    state: Cache<Value>,
    previous_kwh: Option<f64>,
}

struct Batch {
    changes: Vec<Change>,
    deadline: Instant,
    replies: Vec<oneshot::Sender<Result<Status>>>,
}

fn fresh<T>(cache: &Cache<T>, ttl: Duration) -> Option<&T> {
    cache
        .as_ref()
        .filter(|(at, _)| at.elapsed() < ttl.max(MIN_POLL))
        .map(|(_, data)| data)
}

/// An authenticated, cloneable session. Credentials are only used during login.
#[derive(Clone)]
pub struct Client(Arc<Session>);

struct Session {
    http: reqwest::Client,
    token: HeaderValue,
    base: String,
    options: Options,
    discovery: Mutex<Discovery>,
}

impl Client {
    pub async fn login(email: &str, password: &str) -> Result<Self> {
        Self::login_with(email, password, Options::default()).await
    }

    pub async fn login_with(email: &str, password: &str, options: Options) -> Result<Self> {
        Self::authenticate(BASE, email, password, options).await
    }

    pub(crate) async fn authenticate(
        base: &str,
        email: &str,
        password: &str,
        options: Options,
    ) -> Result<Self> {
        let http = http()?;
        let data = send(http.post(format!("{base}/Login/ClientLogin")).json(&json!({
            "Email":email,"Password":password,"Language":0,"AppVersion":"1.19.1.1",
            "Persist":true,"CaptchaResponse":null
        })))
        .await?;
        let token = data["LoginData"]["ContextKey"]
            .as_str()
            .ok_or(Error::Authentication)?;
        Self::new(http, base, token, options)
    }

    /// Resume a session using an existing MELCloud context key.
    pub fn from_token(token: &str, options: Options) -> Result<Self> {
        Self::new(http()?, BASE, token, options)
    }

    fn new(http: reqwest::Client, base: &str, token: &str, options: Options) -> Result<Self> {
        if token.trim().is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Error::Authentication);
        }
        let mut token = HeaderValue::from_str(token).map_err(|_| Error::Authentication)?;
        token.set_sensitive(true);
        Ok(Self(Arc::new(Session {
            http,
            base: base.into(),
            token,
            options,
            discovery: Mutex::default(),
        })))
    }

    /// Secret context key for session reuse. Never log or share it.
    pub fn token(&self) -> &str {
        self.0.token.to_str().expect("validated ASCII context key")
    }

    fn request(&self, method: reqwest::Method, path: &str) -> RequestBuilder {
        self.0
            .http
            .request(method, format!("{}/{path}", self.0.base))
            .header("X-MitsContextKey", self.0.token.clone())
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Accept", "application/json")
    }

    async fn refresh(&self, discovery: &mut Discovery) -> Result<Vec<Entry>> {
        if let Some(entries) = fresh(&discovery.entries, self.0.options.config_interval) {
            return Ok(entries.clone());
        }
        let list = send(self.request(reqwest::Method::GET, "User/ListDevices")).await?;
        let account = send(self.request(reqwest::Method::GET, "User/GetUserDetails")).await?;
        let unit = if account["UseFahrenheit"] == true {
            TemperatureUnit::Fahrenheit
        } else {
            TemperatureUnit::Celsius
        };
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        for building in list
            .as_array()
            .ok_or(Error::Response("expected a building list"))?
        {
            let root = &building["Structure"];
            for parent in std::iter::once(root).chain(children(root, "Floors")) {
                for area in std::iter::once(parent).chain(children(parent, "Areas")) {
                    for conf in children(area, "Devices") {
                        if let Some(info) = Info::parse(conf, unit)
                            && seen.insert(info.id)
                        {
                            entries.push(Entry {
                                info,
                                config: Arc::new(conf.clone()),
                            });
                        }
                    }
                }
            }
        }
        discovery.entries = Some((Instant::now(), entries.clone()));
        Ok(entries)
    }

    /// Discover supported devices across buildings, floors and areas.
    pub async fn devices(&self) -> Result<Vec<Device>> {
        let mut discovery = self.0.discovery.lock().await;
        let entries = self.refresh(&mut discovery).await?;
        Ok(entries
            .into_iter()
            .map(|entry| {
                let info = entry.info;
                let slot = discovery
                    .slots
                    .entry((info.building_id, info.id))
                    .or_default()
                    .clone();
                Device {
                    client: self.clone(),
                    info,
                    slot,
                }
            })
            .collect())
    }
}

fn children<'a>(node: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    node[key].as_array().into_iter().flatten()
}

/// One device. Clones share a cache and a per-device write queue.
#[derive(Clone)]
pub struct Device {
    client: Client,
    info: Info,
    slot: Arc<Slot>,
}

impl Device {
    /// Metadata at discovery. [Status::info] reflects the latest refresh.
    pub fn info(&self) -> &Info {
        &self.info
    }
    pub fn name(&self) -> &str {
        &self.info.name
    }
    pub fn id(&self) -> u64 {
        self.info.id
    }

    async fn entry(&self) -> Result<Entry> {
        let mut discovery = self.client.0.discovery.lock().await;
        self.client
            .refresh(&mut discovery)
            .await?
            .into_iter()
            .find(|e| {
                e.info.id == self.id()
                    && e.info.building_id == self.info.building_id
                    && e.info.kind == self.info.kind
            })
            .ok_or(Error::Unavailable)
    }

    /// Raw device capabilities and diagnostics. May include private identifiers.
    pub async fn properties(&self) -> Result<Value> {
        Ok(self.entry().await?.config["Device"].clone())
    }

    async fn read(&self, cache: &mut Reading) -> Result<(Status, Value)> {
        let entry = self.entry().await?;
        let cached = fresh(&cache.state, self.client.0.options.poll_interval);
        let state = match cached {
            Some(data) => data.clone(),
            None => {
                send(
                    self.client
                        .request(reqwest::Method::GET, "Device/Get")
                        .query(&[("id", self.id()), ("buildingID", self.info.building_id)]),
                )
                .await?
            }
        };
        let status = Status::parse(entry.info, &entry.config, &state, cache.previous_kwh)?;
        if cached.is_none() {
            cache.state = Some((Instant::now(), state.clone()));
        }
        if status.total_kwh.is_some() {
            cache.previous_kwh = status.total_kwh;
        }
        Ok((status, state))
    }

    /// Read current settings and telemetry, respecting the shared poll interval.
    pub async fn status(&self) -> Result<Status> {
        Ok(self.read(&mut *self.slot.state.lock().await).await?.0)
    }

    /// Full device state for diagnostics. May include private identifiers.
    pub async fn raw_state(&self) -> Result<Value> {
        Ok(self.read(&mut *self.slot.state.lock().await).await?.1)
    }

    /// Read model information once. Guest accounts cannot request this endpoint.
    pub async fn units(&self) -> Result<Vec<Unit>> {
        if self.entry().await?.info.access_level == Some(3) {
            return Ok(Vec::new());
        }
        let mut cached = self.slot.units.lock().await;
        if let Some(units) = cached.as_ref() {
            return Ok(units.clone());
        }
        let data = send(
            self.client
                .request(reqwest::Method::POST, "Device/ListDeviceUnits")
                .json(&json!({"deviceId":self.id()})),
        )
        .await?;
        let units: Vec<Unit> =
            serde_json::from_value(data).map_err(|_| Error::Response("expected a unit list"))?;
        *cached = Some(units.clone());
        Ok(units)
    }

    /// Recent daily energy buckets, including today in the server's time zone.
    pub async fn energy(&self) -> Result<Energy> {
        let mut cache = self.slot.energy.lock().await;
        if let Some(report) = fresh(&cache, self.client.0.options.poll_interval) {
            return Ok(report.clone());
        }
        let today = ZonedDateTime::now().date();
        let data = send(
            self.client
                .request(reqwest::Method::POST, "EnergyCost/Report")
                .json(&json!({
                    "DeviceId":self.id(),"UseCurrency":false,
                    "FromDate":format!("{}T00:00:00",today-2.days()),
                    "ToDate":format!("{}T00:00:00",today+2.days())
                })),
        )
        .await?;
        let report: Energy =
            serde_json::from_value(data).map_err(|_| Error::Response("invalid energy report"))?;
        *cache = Some((Instant::now(), report.clone()));
        Ok(report)
    }

    /// Return the changed wire fields only. Does not send a control request.
    pub async fn preview(&self, changes: &[Change]) -> Result<Value> {
        let (status, state) = self.read(&mut *self.slot.state.lock().await).await?;
        command::patch(&status, &state, changes)
    }

    /// Send a batch. During the debounce window concurrent callers share the
    /// same result. Dropping a future after enqueueing does not cancel the write.
    /// The returned state acknowledges the cloud request, not physical actuation.
    pub async fn set(&self, changes: &[Change]) -> Result<Status> {
        let debounce = self.client.0.options.debounce;
        if debounce.is_zero() {
            return self.write(changes).await;
        }
        if changes.is_empty() {
            return Err(Error::Invalid("empty update"));
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut queue = self.slot.pending.lock().await;
            let deadline = Instant::now() + debounce;
            if let Some(batch) = queue.as_mut() {
                batch.changes.extend_from_slice(changes);
                batch.replies.push(tx);
                batch.deadline = deadline;
            } else {
                *queue = Some(Batch {
                    changes: changes.to_vec(),
                    deadline,
                    replies: vec![tx],
                });
                let device = self.clone();
                tokio::spawn(async move { device.flush(deadline).await });
            }
        }
        rx.await.map_err(|_| Error::Interrupted)?
    }

    async fn flush(self, mut deadline: Instant) {
        let batch = loop {
            sleep_until(deadline).await;
            let mut queue = self.slot.pending.lock().await;
            let Some(batch) = queue.as_ref() else { return };
            if batch.deadline <= Instant::now() {
                break queue.take().expect("active batch");
            }
            deadline = batch.deadline;
        };
        let result = self.write(&batch.changes).await;
        for reply in batch.replies {
            let _ = reply.send(result.clone());
        }
    }

    async fn write(&self, changes: &[Change]) -> Result<Status> {
        let mut cache = self.slot.state.lock().await;
        let (status, mut body) = self.read(&mut cache).await?;
        let fields = command::patch(&status, &body, changes)?;
        body.as_object_mut()
            .expect("validated state")
            .extend(fields.as_object().expect("patch object").clone());
        body["DeviceType"] = json!(self.info.kind as u8);
        let path = match self.info.kind {
            Kind::AirToAir => "Device/SetAta",
            Kind::AirToWater => "Device/SetAtw",
            Kind::Ventilator => "Device/SetErv",
        };
        let entry = self.entry().await?;
        let response = send(self.client.request(reqwest::Method::POST, path).json(&body)).await?;
        let updated = Status::parse(entry.info, &entry.config, &response, cache.previous_kwh)?;
        cache.state = Some((Instant::now(), response));
        Ok(updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn minimum_interval_and_expiry() {
        let cached = Some((Instant::now(), 42));
        tokio::time::advance(Duration::from_secs(59)).await;
        assert_eq!(fresh(&cached, Duration::ZERO), Some(&42));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(fresh(&cached, Duration::ZERO), None);
        assert_eq!(fresh(&cached, Duration::from_secs(120)), Some(&42));
    }
}
