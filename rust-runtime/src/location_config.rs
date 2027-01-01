//! Host-side Location & GPS configuration, validation, GPX route parser, and
//! Apple `NSKeyedArchiver` `NSArray<CLLocation>` plist serializer for
//! `locationd`'s native `com.apple.locationd.simulation` MIG service.

use crate::pack::Device;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;

/// Default coordinates (Cupertino / Apple Infinite Loop) used when enabling
/// fixed-location simulation for the first time.
pub const DEFAULT_LATITUDE: f64 = 37.33182;
pub const DEFAULT_LONGITUDE: f64 = -122.03118;
pub const DEFAULT_ALTITUDE: f64 = 18.0;
pub const DEFAULT_HORIZONTAL_ACCURACY: f64 = 5.0;
pub const DEFAULT_VERTICAL_ACCURACY: f64 = 3.0;
pub const DEFAULT_SPEED_MPS: f64 = 0.0;
pub const DEFAULT_COURSE_DEG: f64 = 0.0;
pub const DEFAULT_GPX_SPEED_MULTIPLIER: f64 = 1.0;
pub const DEFAULT_GPX_INTERVAL_SECS: f64 = 1.0;

/// Seconds between Unix epoch (1970-01-01) and CoreFoundation absolute epoch (2001-01-01).
pub const CF_ABSOLUTE_TIME_OFFSET: f64 = 978_307_200.0;

/// Maximum GPX waypoints accepted per route to keep memory & UI rendering bounded.
pub const MAX_GPX_POINTS: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocationMode {
    Disabled,
    Fixed,
    GpxRoute,
}

impl Default for LocationMode {
    fn default() -> Self {
        Self::Disabled
    }
}

impl LocationMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Fixed => "fixed",
            Self::GpxRoute => "gpx_route",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Disabled => "Off",
            Self::Fixed => "Fixed",
            Self::GpxRoute => "GPX Route",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "disabled" | "off" | "none" => Some(Self::Disabled),
            "fixed" | "static" | "point" => Some(Self::Fixed),
            "gpx" | "gpx_route" | "route" => Some(Self::GpxRoute),
            _ => None,
        }
    }
}

/// Hardware/radio source used to deliver the simulated location to `locationd`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocationSource {
    /// Device-appropriate default: GPS on iPhone, Wi-Fi / Network on iPod.
    Auto,
    /// Satellite GPS provider (`CLGpsLocationProvider`, iPhone only).
    Gps,
    /// Wi-Fi / Network provider (`CLWifiLocationProvider`, iPhone & iPod; requires Wi-Fi Connected).
    Wifi,
    /// Cellular tower provider (`CLCellLocationProvider`, iPhone only; requires Baseband registered).
    Cellular,
}

impl Default for LocationSource {
    fn default() -> Self {
        Self::Auto
    }
}

impl LocationSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Gps => "gps",
            Self::Wifi => "wifi",
            Self::Cellular => "cellular",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Gps => "GPS",
            Self::Wifi => "Wi-Fi",
            Self::Cellular => "Cellular",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "gps" | "gnss" => Some(Self::Gps),
            "wifi" | "wi-fi" | "network" => Some(Self::Wifi),
            "cellular" | "cell" => Some(Self::Cellular),
            _ => None,
        }
    }

    pub fn allowed_for_device(device: Device) -> &'static [Self] {
        if device.has_baseband() {
            &[Self::Auto, Self::Gps, Self::Wifi, Self::Cellular]
        } else {
            &[Self::Auto, Self::Wifi]
        }
    }

    pub fn is_supported_on(self, device: Device) -> bool {
        device.has_baseband() || matches!(self, Self::Auto | Self::Wifi)
    }

    /// Resolve `Auto` to a concrete provider for the given hardware capability.
    pub fn resolve(self, device: Device) -> ResolvedLocationSource {
        match self {
            Self::Auto => {
                if device.has_baseband() {
                    ResolvedLocationSource::Gps
                } else {
                    ResolvedLocationSource::Wifi
                }
            }
            Self::Gps if device.has_baseband() => ResolvedLocationSource::Gps,
            Self::Cellular if device.has_baseband() => ResolvedLocationSource::Cellular,
            Self::Wifi | Self::Gps | Self::Cellular => ResolvedLocationSource::Wifi,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedLocationSource {
    Gps,
    Wifi,
    Cellular,
}

impl ResolvedLocationSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gps => "gps",
            Self::Wifi => "wifi",
            Self::Cellular => "cellular",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Gps => "GPS",
            Self::Wifi => "Wi-Fi / Network",
            Self::Cellular => "Cellular",
        }
    }

    /// CoreLocation `kCLLocationCodingKeyType` integer used by `locationd`'s
    /// `CLSimulationController::notifySimulatedLocation_nl`.
    ///
    /// Verified from both iOS 5.1.1 (`9B206` `tbb` at `0x1b0fea`) and iOS 6.1.3
    /// (`10B329` `subs r0, #1; tbb [pc, r0]` at `0x1fa740`):
    /// - `1` (`r0=0`): `CLGpsLocationProvider` (GPS, iPhone with GPS hardware)
    /// - `2` (`r0=1`): `CLNmeaLocationProvider` (`"nmea"`)
    /// - `3` (`r0=2`): `CLAccessoryLocationProvider` (`"accessory"`, returns NULL without accessory)
    /// - `4` (`r0=3`): `CLWifiLocationProvider` (`"wifi"`, capability bit `0x2`)
    /// - `5` (`r0=4`): `CLSkyhookLocationProvider` (`"skyhook"`, legacy/unsubscribed on iOS 6 — drops fixes!)
    /// - `6`/`7`/`8` (`r0=5..7`): `CLUnifiedCellLocationProvider` (`"UnifiedCell"`, capability bit `0x1`)
    /// - `0` / `>=10`: `CLSimulatedLocationProvider` (`"simulated"`, generic fallback)
    pub fn cl_location_type(self) -> i64 {
        match self {
            Self::Gps => 1,
            Self::Wifi => 4,
            Self::Cellular => 6,
        }
    }

    /// Default horizontal accuracy floor appropriate for each provider type when
    /// a user switches source without overriding accuracy.
    pub fn typical_horizontal_accuracy(self) -> f64 {
        match self {
            Self::Gps => 5.0,
            Self::Wifi => 65.0,
            Self::Cellular => 300.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GpxPoint {
    pub latitude: f64,
    pub longitude: f64,
    pub altitude: Option<f64>,
    /// Elapsed seconds from the start of the route, if timestamps were present.
    pub time_secs: Option<f64>,
    pub speed: Option<f64>,
    pub course: Option<f64>,
}

impl GpxPoint {
    pub fn to_json(&self) -> Value {
        json!({
            "latitude": self.latitude,
            "longitude": self.longitude,
            "altitude": self.altitude,
            "time_secs": self.time_secs,
            "speed": self.speed,
            "course": self.course,
        })
    }

    pub fn from_json(v: &Value) -> Result<Self> {
        let lat = v.get("latitude").and_then(Value::as_f64).context("missing latitude")?;
        let lon = v.get("longitude").and_then(Value::as_f64).context("missing longitude")?;
        validate_latitude(lat)?;
        validate_longitude(lon)?;
        let altitude = match v.get("altitude").and_then(Value::as_f64) {
            Some(a) => {
                validate_altitude(a)?;
                Some(a)
            }
            None => None,
        };
        let time_secs = v
            .get("time_secs")
            .and_then(Value::as_f64)
            .filter(|t| t.is_finite() && *t >= 0.0);
        let speed = match v.get("speed").and_then(Value::as_f64) {
            Some(s) => {
                validate_speed(s)?;
                Some(s)
            }
            None => None,
        };
        let course = match v.get("course").and_then(Value::as_f64) {
            Some(c) => {
                validate_course(c)?;
                Some(c)
            }
            None => None,
        };
        Ok(Self {
            latitude: lat,
            longitude: lon,
            altitude,
            time_secs,
            speed,
            course,
        })
    }
}

/// Concrete location fix delivered to `locationd`.
#[derive(Clone, Debug, PartialEq)]
pub struct SimulatedFix {
    pub latitude: f64,
    pub longitude: f64,
    pub altitude: f64,
    pub horizontal_accuracy: f64,
    pub vertical_accuracy: f64,
    pub speed: f64,
    pub course: f64,
    /// CoreFoundation absolute timestamp (seconds since 2001-01-01T00:00:00Z).
    pub cf_timestamp: f64,
    /// CoreLocation `kCLLocationCodingKeyType` (`1`=GPS, `4`=Wi-Fi, `6`=UnifiedCell).
    pub cl_type: i64,
}

impl SimulatedFix {
    pub fn to_json(&self) -> Value {
        json!({
            "latitude": self.latitude,
            "longitude": self.longitude,
            "altitude": self.altitude,
            "horizontal_accuracy": self.horizontal_accuracy,
            "vertical_accuracy": self.vertical_accuracy,
            "speed": self.speed,
            "course": self.course,
            "cf_timestamp": self.cf_timestamp,
            "unix_timestamp": self.cf_timestamp + CF_ABSOLUTE_TIME_OFFSET,
            "cl_type": self.cl_type,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct LocationPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub latitude: f64,
    pub longitude: f64,
    pub altitude: f64,
}

pub const LOCATION_PRESETS: &[LocationPreset] = &[
    LocationPreset { id: "cupertino", label: "Cupertino", latitude: 37.33182, longitude: -122.03118, altitude: 18.0 },
    LocationPreset { id: "beijing", label: "Beijing", latitude: 39.90420, longitude: 116.40740, altitude: 43.0 },
    LocationPreset { id: "shanghai", label: "Shanghai", latitude: 31.23040, longitude: 121.47370, altitude: 4.0 },
    LocationPreset { id: "tokyo", label: "Tokyo", latitude: 35.68124, longitude: 139.76712, altitude: 12.0 },
    LocationPreset { id: "london", label: "London", latitude: 51.50735, longitude: -0.12776, altitude: 11.0 },
    LocationPreset { id: "new_york", label: "New York", latitude: 40.71278, longitude: -74.00597, altitude: 10.0 },
];

#[derive(Clone, Debug, PartialEq)]
pub struct LocationConfig {
    pub mode: LocationMode,
    pub source: LocationSource,
    pub signal_lost: bool,
    pub latitude: f64,
    pub longitude: f64,
    pub altitude: f64,
    pub horizontal_accuracy: f64,
    pub vertical_accuracy: f64,
    pub speed: f64,
    pub course: f64,
    pub gpx_path: Option<String>,
    pub gpx_name: Option<String>,
    pub gpx_points: Vec<GpxPoint>,
    pub gpx_playing: bool,
    pub gpx_loop: bool,
    pub gpx_speed_multiplier: f64,
    pub gpx_interval_secs: f64,
}

impl Default for LocationConfig {
    fn default() -> Self {
        Self {
            mode: LocationMode::Disabled,
            source: LocationSource::Auto,
            signal_lost: false,
            latitude: DEFAULT_LATITUDE,
            longitude: DEFAULT_LONGITUDE,
            altitude: DEFAULT_ALTITUDE,
            horizontal_accuracy: DEFAULT_HORIZONTAL_ACCURACY,
            vertical_accuracy: DEFAULT_VERTICAL_ACCURACY,
            speed: DEFAULT_SPEED_MPS,
            course: DEFAULT_COURSE_DEG,
            gpx_path: None,
            gpx_name: None,
            gpx_points: Vec::new(),
            gpx_playing: false,
            gpx_loop: true,
            gpx_speed_multiplier: DEFAULT_GPX_SPEED_MULTIPLIER,
            gpx_interval_secs: DEFAULT_GPX_INTERVAL_SECS,
        }
    }
}

impl LocationConfig {
    pub fn validate(&self) -> Result<()> {
        validate_latitude(self.latitude)?;
        validate_longitude(self.longitude)?;
        validate_altitude(self.altitude)?;
        validate_horizontal_accuracy(self.horizontal_accuracy)?;
        validate_vertical_accuracy(self.vertical_accuracy)?;
        validate_speed(self.speed)?;
        validate_course(self.course)?;
        validate_gpx_speed_multiplier(self.gpx_speed_multiplier)?;
        validate_gpx_interval_secs(self.gpx_interval_secs)?;
        if self.gpx_points.len() > MAX_GPX_POINTS {
            anyhow::bail!(
                "GPX route has {} points (max {})",
                self.gpx_points.len(),
                MAX_GPX_POINTS
            );
        }
        for (idx, pt) in self.gpx_points.iter().enumerate() {
            validate_latitude(pt.latitude)
                .with_context(|| format!("GPX point #{idx} latitude"))?;
            validate_longitude(pt.longitude)
                .with_context(|| format!("GPX point #{idx} longitude"))?;
            if let Some(alt) = pt.altitude {
                validate_altitude(alt).with_context(|| format!("GPX point #{idx} altitude"))?;
            }
            if let Some(spd) = pt.speed {
                validate_speed(spd).with_context(|| format!("GPX point #{idx} speed"))?;
            }
            if let Some(crs) = pt.course {
                validate_course(crs).with_context(|| format!("GPX point #{idx} course"))?;
            }
        }
        if self.mode == LocationMode::GpxRoute && self.gpx_points.is_empty() {
            anyhow::bail!("GPX route mode requires at least 1 loaded waypoint");
        }
        Ok(())
    }

    pub fn validate_for_device(&self, device: Device) -> Result<()> {
        self.validate()?;
        if !self.source.is_supported_on(device) {
            anyhow::bail!(
                "Location source '{}' is not available on {} (no GPS/cellular hardware; use Auto or Wi-Fi)",
                self.source.label(),
                device.display_name()
            );
        }
        Ok(())
    }

    /// Normalize settings that are incompatible with the target device (e.g.
    /// loading a saved profile on an iPod clamps GPS/Cellular -> Auto).
    pub fn sanitize_for_device(&mut self, device: Device) {
        if !self.source.is_supported_on(device) {
            self.source = LocationSource::Auto;
        }
        if self.mode == LocationMode::GpxRoute && self.gpx_points.is_empty() {
            self.mode = LocationMode::Disabled;
            self.gpx_playing = false;
        }
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Build a `SimulatedFix` for Fixed mode or for a specific GPX point index.
    pub fn fix_at(&self, device: Device, gpx_index: usize, cf_timestamp: f64) -> Option<SimulatedFix> {
        let resolved = self.source.resolve(device);
        let cl_type = resolved.cl_location_type();
        match self.mode {
            LocationMode::Disabled => None,
            LocationMode::Fixed => Some(SimulatedFix {
                latitude: self.latitude,
                longitude: self.longitude,
                altitude: self.altitude,
                horizontal_accuracy: self.horizontal_accuracy,
                vertical_accuracy: self.vertical_accuracy,
                speed: self.speed,
                course: self.course,
                cf_timestamp,
                cl_type,
            }),
            LocationMode::GpxRoute => {
                let pt = self.gpx_points.get(gpx_index).or_else(|| self.gpx_points.last())?;
                Some(SimulatedFix {
                    latitude: pt.latitude,
                    longitude: pt.longitude,
                    altitude: pt.altitude.unwrap_or(self.altitude),
                    horizontal_accuracy: self.horizontal_accuracy,
                    vertical_accuracy: if pt.altitude.is_some() {
                        self.vertical_accuracy
                    } else {
                        -1.0
                    },
                    speed: pt.speed.unwrap_or(self.speed),
                    course: pt.course.unwrap_or(self.course),
                    cf_timestamp,
                    cl_type,
                })
            }
        }
    }

    /// Compute the delay in seconds until the next GPX waypoint from `index`.
    pub fn gpx_step_delay_secs(&self, index: usize) -> f64 {
        let base = if let (Some(curr), Some(next)) =
            (self.gpx_points.get(index), self.gpx_points.get(index + 1))
        {
            match (curr.time_secs, next.time_secs) {
                (Some(t0), Some(t1)) if t1 > t0 => (t1 - t0).clamp(0.1, 300.0),
                _ => self.gpx_interval_secs,
            }
        } else {
            self.gpx_interval_secs
        };
        (base / self.gpx_speed_multiplier.clamp(0.25, 20.0)).clamp(0.15, 60.0)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "mode": self.mode.as_str(),
            "source": self.source.as_str(),
            "signal_lost": self.signal_lost,
            "latitude": self.latitude,
            "longitude": self.longitude,
            "altitude": self.altitude,
            "horizontal_accuracy": self.horizontal_accuracy,
            "vertical_accuracy": self.vertical_accuracy,
            "speed": self.speed,
            "course": self.course,
            "gpx_path": self.gpx_path,
            "gpx_name": self.gpx_name,
            "gpx_point_count": self.gpx_points.len(),
            "gpx_points": self.gpx_points.iter().map(GpxPoint::to_json).collect::<Vec<_>>(),
            "gpx_playing": self.gpx_playing,
            "gpx_loop": self.gpx_loop,
            "gpx_speed_multiplier": self.gpx_speed_multiplier,
            "gpx_interval_secs": self.gpx_interval_secs,
        })
    }

    pub fn from_json(value: &Value) -> Self {
        let mut cfg = Self::default();
        let _ = cfg.apply_json_patch(value, None);
        cfg
    }

    /// Merge fields from a JSON patch object, validating strictly before
    /// returning. When `device` is `Some`, also enforces device capabilities.
    pub fn apply_json_patch(&mut self, patch: &Value, device: Option<Device>) -> Result<()> {
        let Some(obj) = patch.as_object() else {
            anyhow::bail!("location config must be a JSON object");
        };
        let mut next = self.clone();

        if let Some(v) = obj.get("mode") {
            let raw = v.as_str().context("mode must be a string")?;
            next.mode = LocationMode::parse(raw).with_context(|| {
                format!("unknown location mode {raw:?} (expected disabled, fixed, or gpx_route)")
            })?;
        }
        if let Some(v) = obj.get("source") {
            let raw = v.as_str().context("source must be a string")?;
            next.source = LocationSource::parse(raw).with_context(|| {
                format!("unknown location source {raw:?} (expected auto, gps, wifi, or cellular)")
            })?;
        }
        if let Some(v) = obj.get("signal_lost") {
            next.signal_lost = v.as_bool().context("signal_lost must be a boolean")?;
        }
        if let Some(v) = obj.get("latitude") {
            let lat = v.as_f64().context("latitude must be a number")?;
            validate_latitude(lat)?;
            next.latitude = lat;
        }
        if let Some(v) = obj.get("longitude") {
            let lon = v.as_f64().context("longitude must be a number")?;
            validate_longitude(lon)?;
            next.longitude = lon;
        }
        if let Some(v) = obj.get("altitude") {
            let alt = v.as_f64().context("altitude must be a number")?;
            validate_altitude(alt)?;
            next.altitude = alt;
        }
        if let Some(v) = obj.get("horizontal_accuracy") {
            let ha = v.as_f64().context("horizontal_accuracy must be a number")?;
            validate_horizontal_accuracy(ha)?;
            next.horizontal_accuracy = ha;
        }
        if let Some(v) = obj.get("vertical_accuracy") {
            let va = v.as_f64().context("vertical_accuracy must be a number")?;
            validate_vertical_accuracy(va)?;
            next.vertical_accuracy = va;
        }
        if let Some(v) = obj.get("speed") {
            let s = v.as_f64().context("speed must be a number")?;
            validate_speed(s)?;
            next.speed = s;
        }
        if let Some(v) = obj.get("course") {
            let c = v.as_f64().context("course must be a number")?;
            validate_course(c)?;
            next.course = c;
        }
        if let Some(v) = obj.get("gpx_xml") {
            let xml = v.as_str().context("gpx_xml must be a string")?;
            let parsed = parse_gpx_xml(xml)?;
            next.gpx_name = parsed.name;
            next.gpx_points = parsed.points;
            next.gpx_path = obj
                .get("gpx_path")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
        } else if let Some(v) = obj.get("gpx_file") {
            let path = v.as_str().context("gpx_file must be a file path string")?;
            let parsed = parse_gpx_file(Path::new(path))?;
            next.gpx_name = parsed.name;
            next.gpx_points = parsed.points;
            next.gpx_path = Some(path.to_string());
        } else {
            if let Some(v) = obj.get("gpx_path") {
                next.gpx_path = if v.is_null() {
                    None
                } else {
                    Some(v.as_str().context("gpx_path must be string or null")?.to_string())
                };
            }
            if let Some(v) = obj.get("gpx_name") {
                next.gpx_name = if v.is_null() {
                    None
                } else {
                    Some(v.as_str().context("gpx_name must be string or null")?.to_string())
                };
            }
            if let Some(v) = obj.get("gpx_points") {
                let arr = v.as_array().context("gpx_points must be an array")?;
                let mut pts = Vec::with_capacity(arr.len());
                for item in arr {
                    pts.push(GpxPoint::from_json(item)?);
                }
                next.gpx_points = pts;
            }
        }
        if let Some(v) = obj.get("gpx_playing") {
            next.gpx_playing = v.as_bool().context("gpx_playing must be a boolean")?;
        }
        if let Some(v) = obj.get("gpx_loop") {
            next.gpx_loop = v.as_bool().context("gpx_loop must be a boolean")?;
        }
        if let Some(v) = obj.get("gpx_speed_multiplier") {
            let m = v.as_f64().context("gpx_speed_multiplier must be a number")?;
            validate_gpx_speed_multiplier(m)?;
            next.gpx_speed_multiplier = m;
        }
        if let Some(v) = obj.get("gpx_interval_secs") {
            let i = v.as_f64().context("gpx_interval_secs must be a number")?;
            validate_gpx_interval_secs(i)?;
            next.gpx_interval_secs = i;
        }

        if let Some(dev) = device {
            next.validate_for_device(dev)?;
        } else {
            next.validate()?;
        }
        *self = next;
        Ok(())
    }
}

pub fn validate_latitude(lat: f64) -> Result<()> {
    ensure!(lat.is_finite(), "Latitude must be a finite number");
    ensure!(
        (-90.0..=90.0).contains(&lat),
        "Latitude must be between -90.0 and 90.0 (got {lat})"
    );
    Ok(())
}

pub fn validate_longitude(lon: f64) -> Result<()> {
    ensure!(lon.is_finite(), "Longitude must be a finite number");
    ensure!(
        (-180.0..=180.0).contains(&lon),
        "Longitude must be between -180.0 and 180.0 (got {lon})"
    );
    Ok(())
}

pub fn validate_altitude(alt: f64) -> Result<()> {
    ensure!(alt.is_finite(), "Altitude must be a finite number");
    ensure!(
        (-500.0..=100_000.0).contains(&alt),
        "Altitude must be between -500 m and 100,000 m (got {alt})"
    );
    Ok(())
}

pub fn validate_horizontal_accuracy(acc: f64) -> Result<()> {
    ensure!(acc.is_finite(), "Horizontal accuracy must be a finite number");
    ensure!(
        (1.0..=100_000.0).contains(&acc),
        "Horizontal accuracy must be between 1 m and 100,000 m (got {acc})"
    );
    Ok(())
}

pub fn validate_vertical_accuracy(acc: f64) -> Result<()> {
    ensure!(acc.is_finite(), "Vertical accuracy must be a finite number");
    ensure!(
        acc == -1.0 || (0.5..=100_000.0).contains(&acc),
        "Vertical accuracy must be -1 (unavailable) or between 0.5 m and 100,000 m (got {acc})"
    );
    Ok(())
}

pub fn validate_speed(speed: f64) -> Result<()> {
    ensure!(speed.is_finite(), "Speed must be a finite number");
    ensure!(
        speed == -1.0 || (0.0..=1000.0).contains(&speed),
        "Speed must be -1 (unavailable) or between 0 and 1000 m/s (got {speed})"
    );
    Ok(())
}

pub fn validate_course(course: f64) -> Result<()> {
    ensure!(course.is_finite(), "Course must be a finite number");
    ensure!(
        course == -1.0 || (0.0..=360.0).contains(&course),
        "Course must be -1 (unavailable) or between 0 and 360 degrees (got {course})"
    );
    Ok(())
}

pub fn validate_gpx_speed_multiplier(mult: f64) -> Result<()> {
    ensure!(mult.is_finite(), "GPX speed multiplier must be a finite number");
    ensure!(
        (0.25..=20.0).contains(&mult),
        "GPX speed multiplier must be between 0.25x and 20.0x (got {mult})"
    );
    Ok(())
}

pub fn validate_gpx_interval_secs(secs: f64) -> Result<()> {
    ensure!(secs.is_finite(), "GPX interval must be a finite number");
    ensure!(
        (0.2..=60.0).contains(&secs),
        "GPX step interval must be between 0.2 s and 60.0 s (got {secs})"
    );
    Ok(())
}

/// Parsed GPX route metadata + normalized waypoints with derived course/speed.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedGpxRoute {
    pub name: Option<String>,
    pub points: Vec<GpxPoint>,
}

pub fn parse_gpx_file(path: &Path) -> Result<ParsedGpxRoute> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read GPX file {}", path.display()))?;
    parse_gpx_xml(&text).with_context(|| format!("parse GPX file {}", path.display()))
}

/// Parse GPX 1.0 / 1.1 XML (`<trkpt>`, `<rtept>`, or `<wpt>`), computing
/// haversine bearing (`course`) and ground speed (`speed`) for consecutive
/// segments whenever not explicitly provided.
pub fn parse_gpx_xml(xml: &str) -> Result<ParsedGpxRoute> {
    let doc = roxmltree::Document::parse(xml).context("invalid GPX XML syntax")?;
    let root = doc.root_element();
    ensure!(
        root.tag_name().name().eq_ignore_ascii_case("gpx"),
        "expected root <gpx> element, found <{}>",
        root.tag_name().name()
    );

    let mut name: Option<String> = None;
    let mut trk_pts = Vec::new();
    let mut rte_pts = Vec::new();
    let mut wpt_pts = Vec::new();

    for node in doc.descendants().filter(|n| n.is_element()) {
        let tag = node.tag_name().name();
        if tag.eq_ignore_ascii_case("name") && name.is_none() {
            if let Some(t) = node.text().map(str::trim).filter(|s| !s.is_empty()) {
                name = Some(t.to_string());
            }
        }
        if tag.eq_ignore_ascii_case("trkpt") {
            trk_pts.push(parse_gpx_point_node(node)?);
        } else if tag.eq_ignore_ascii_case("rtept") {
            rte_pts.push(parse_gpx_point_node(node)?);
        } else if tag.eq_ignore_ascii_case("wpt") {
            wpt_pts.push(parse_gpx_point_node(node)?);
        }
    }

    let mut raw = if !trk_pts.is_empty() {
        trk_pts
    } else if !rte_pts.is_empty() {
        rte_pts
    } else {
        wpt_pts
    };

    ensure!(
        !raw.is_empty(),
        "GPX file contains no <trkpt>, <rtept>, or <wpt> coordinates"
    );
    ensure!(
        raw.len() <= MAX_GPX_POINTS,
        "GPX file has {} points (max {})",
        raw.len(),
        MAX_GPX_POINTS
    );

    // Normalize absolute ISO-8601 timestamps to elapsed seconds from point 0.
    let base_time = raw.iter().find_map(|p| p.time_secs);
    if let Some(t0) = base_time {
        for p in &mut raw {
            if let Some(t) = p.time_secs {
                p.time_secs = Some((t - t0).max(0.0));
            }
        }
    }

    // Derive course and speed between consecutive waypoints when absent.
    for i in 0..raw.len() {
        let next_idx = if i + 1 < raw.len() {
            Some(i + 1)
        } else if i > 0 {
            Some(i - 1)
        } else {
            None
        };
        if let Some(j) = next_idx {
            let (lat_a, lon_a, time_a, lat_b, lon_b, time_b) = if j > i {
                (
                    raw[i].latitude,
                    raw[i].longitude,
                    raw[i].time_secs,
                    raw[j].latitude,
                    raw[j].longitude,
                    raw[j].time_secs,
                )
            } else {
                (
                    raw[j].latitude,
                    raw[j].longitude,
                    raw[j].time_secs,
                    raw[i].latitude,
                    raw[i].longitude,
                    raw[i].time_secs,
                )
            };
            let dist = haversine_meters(lat_a, lon_a, lat_b, lon_b);
            if raw[i].course.is_none() && dist > 0.1 {
                raw[i].course = Some(initial_bearing_deg(lat_a, lon_a, lat_b, lon_b));
            }
            if raw[i].speed.is_none() {
                let dt = match (time_a, time_b) {
                    (Some(ta), Some(tb)) if tb > ta => tb - ta,
                    _ => DEFAULT_GPX_INTERVAL_SECS,
                };
                raw[i].speed = Some((dist / dt).min(1000.0));
            }
        }
    }

    Ok(ParsedGpxRoute { name, points: raw })
}

fn parse_gpx_point_node(node: roxmltree::Node<'_, '_>) -> Result<GpxPoint> {
    let lat_str = node.attribute("lat").context("GPX point missing lat attribute")?;
    let lon_str = node.attribute("lon").context("GPX point missing lon attribute")?;
    let latitude: f64 = lat_str
        .trim()
        .parse()
        .with_context(|| format!("invalid GPX lat {lat_str:?}"))?;
    let longitude: f64 = lon_str
        .trim()
        .parse()
        .with_context(|| format!("invalid GPX lon {lon_str:?}"))?;
    validate_latitude(latitude)?;
    validate_longitude(longitude)?;

    let mut altitude = None;
    let mut time_secs = None;
    let mut speed = None;
    let mut course = None;

    for child in node.children().filter(|c| c.is_element()) {
        let tag = child.tag_name().name();
        let Some(text) = child.text().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if tag.eq_ignore_ascii_case("ele") {
            let alt: f64 = text
                .parse()
                .with_context(|| format!("invalid GPX <ele> {text:?}"))?;
            validate_altitude(alt)?;
            altitude = Some(alt);
        } else if tag.eq_ignore_ascii_case("time") {
            time_secs = parse_iso8601_unix_secs(text);
        } else if tag.eq_ignore_ascii_case("speed") {
            if let Ok(s) = text.parse::<f64>() {
                if validate_speed(s).is_ok() {
                    speed = Some(s);
                }
            }
        } else if tag.eq_ignore_ascii_case("course") {
            if let Ok(c) = text.parse::<f64>() {
                if validate_course(c).is_ok() {
                    course = Some(c);
                }
            }
        }
    }

    Ok(GpxPoint {
        latitude,
        longitude,
        altitude,
        time_secs,
        speed,
        course,
    })
}

/// Minimal ISO-8601 UTC/offset timestamp parser (`YYYY-MM-DDTHH:MM:SS[.fff][Z|±HH:MM]`).
pub fn parse_iso8601_unix_secs(s: &str) -> Option<f64> {
    let s = s.trim();
    let (date_part, rest) = s.split_once('T').or_else(|| s.split_once('t'))?;
    let mut dp = date_part.split('-');
    let year: i64 = dp.next()?.parse().ok()?;
    let month: u32 = dp.next()?.parse().ok()?;
    let day: u32 = dp.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let (time_part, tz_offset_secs): (&str, i64) = if let Some(t) = rest.strip_suffix('Z').or_else(|| rest.strip_suffix('z')) {
        (t, 0)
    } else if let Some(pos) = rest.rfind(['+', '-']) {
        let sign = if &rest[pos..pos + 1] == "+" { 1i64 } else { -1i64 };
        let tz = &rest[pos + 1..];
        let (th, tm) = tz.split_once(':').unwrap_or((tz, "0"));
        let off = sign * (th.parse::<i64>().ok()? * 3600 + tm.parse::<i64>().ok()? * 60);
        (&rest[..pos], off)
    } else {
        (rest, 0)
    };

    let mut tp = time_part.split(':');
    let hour: u32 = tp.next()?.parse().ok()?;
    let min: u32 = tp.next()?.parse().ok()?;
    let sec_str = tp.next()?;
    let sec: f64 = sec_str.parse().ok()?;
    if hour > 23 || min > 59 || !(0.0..61.0).contains(&sec) {
        return None;
    }

    let days = days_from_civil(year, month, day);
    Some((days * 86_400 + i64::from(hour) * 3600 + i64::from(min) * 60 - tz_offset_secs) as f64 + sec)
}

/// Howard Hinnant's civil-from-days inverse (days since 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

pub fn haversine_meters(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let r = 6_371_000.0_f64;
    let dlat = (lat2 - lat1).to_radians();
    let dlon = (lon2 - lon1).to_radians();
    let a = (dlat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (dlon / 2.0).sin().powi(2);
    2.0 * r * a.sqrt().min(1.0).asin()
}

pub fn initial_bearing_deg(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let phi1 = lat1.to_radians();
    let phi2 = lat2.to_radians();
    let dlon = (lon2 - lon1).to_radians();
    let y = dlon.sin() * phi2.cos();
    let x = phi1.cos() * phi2.sin() - phi1.sin() * phi2.cos() * dlon.cos();
    (y.atan2(x).to_degrees() + 360.0) % 360.0
}

/// Encode `&[SimulatedFix]` as an Apple `NSKeyedArchiver` XML plist archiving
/// an `NSArray<CLLocation>` compatible with `locationd`'s
/// `CLSimulationDaemonAppendSimulatedLocations` (`[NSKeyedUnarchiver unarchiveObjectWithData:]`).
///
/// Format verified directly from iOS 6.1.3 `CoreLocation.framework/Support/SimulationScenarios/*.plist`
/// and disassembly of `CLSimulationDaemonAppendSimulatedLocations` (`0x1b82cc`).
pub fn encode_cllocation_array_plist(fixes: &[SimulatedFix]) -> Vec<u8> {
    // Object table layout:
    //   0: "$null"
    //   1: NSArray root { "$class": UID(2), "NS.objects": [UID(4), UID(5), ...] }
    //   2: { "$classes": ["NSArray", "NSObject"], "$classname": "NSArray" }
    //   3: { "$classes": ["CLLocation", "NSObject"], "$classname": "CLLocation" }
    //   4..: CLLocation dictionaries
    let mut out = String::with_capacity(512 + fixes.len() * 512);
    out.push_str(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \t<key>$archiver</key>\n\
         \t<string>NSKeyedArchiver</string>\n\
         \t<key>$objects</key>\n\
         \t<array>\n\
         \t\t<string>$null</string>\n\
         \t\t<dict>\n\
         \t\t\t<key>$class</key>\n\
         \t\t\t<dict><key>CF$UID</key><integer>2</integer></dict>\n\
         \t\t\t<key>NS.objects</key>\n\
         \t\t\t<array>\n",
    );
    for i in 0..fixes.len() {
        out.push_str(&format!(
            "\t\t\t\t<dict><key>CF$UID</key><integer>{}</integer></dict>\n",
            4 + i
        ));
    }
    out.push_str(
        "\t\t\t</array>\n\
         \t\t</dict>\n\
         \t\t<dict>\n\
         \t\t\t<key>$classes</key>\n\
         \t\t\t<array><string>NSArray</string><string>NSObject</string></array>\n\
         \t\t\t<key>$classname</key>\n\
         \t\t\t<string>NSArray</string>\n\
         \t\t</dict>\n\
         \t\t<dict>\n\
         \t\t\t<key>$classes</key>\n\
         \t\t\t<array><string>CLLocation</string><string>NSObject</string></array>\n\
         \t\t\t<key>$classname</key>\n\
         \t\t\t<string>CLLocation</string>\n\
         \t\t</dict>\n",
    );
    for fix in fixes {
        out.push_str(&format!(
            "\t\t<dict>\n\
             \t\t\t<key>$class</key>\n\
             \t\t\t<dict><key>CF$UID</key><integer>3</integer></dict>\n\
             \t\t\t<key>kCLLocationCodingKeyAltitude</key>\n\
             \t\t\t<real>{:.6}</real>\n\
             \t\t\t<key>kCLLocationCodingKeyCoordinateLatitude</key>\n\
             \t\t\t<real>{:.8}</real>\n\
             \t\t\t<key>kCLLocationCodingKeyCoordinateLongitude</key>\n\
             \t\t\t<real>{:.8}</real>\n\
             \t\t\t<key>kCLLocationCodingKeyCourse</key>\n\
             \t\t\t<real>{:.4}</real>\n\
             \t\t\t<key>kCLLocationCodingKeyHorizontalAccuracy</key>\n\
             \t\t\t<real>{:.4}</real>\n\
             \t\t\t<key>kCLLocationCodingKeyLifespan</key>\n\
             \t\t\t<real>30.0</real>\n\
             \t\t\t<key>kCLLocationCodingKeySpeed</key>\n\
             \t\t\t<real>{:.4}</real>\n\
             \t\t\t<key>kCLLocationCodingKeyTimestamp</key>\n\
             \t\t\t<real>{:.6}</real>\n\
             \t\t\t<key>kCLLocationCodingKeyType</key>\n\
             \t\t\t<integer>{}</integer>\n\
             \t\t\t<key>kCLLocationCodingKeyVerticalAccuracy</key>\n\
             \t\t\t<real>{:.4}</real>\n\
             \t\t</dict>\n",
            fix.altitude,
            fix.latitude,
            fix.longitude,
            fix.course,
            fix.horizontal_accuracy,
            fix.speed,
            fix.cf_timestamp,
            fix.cl_type,
            fix.vertical_accuracy,
        ));
    }
    out.push_str(
        "\t</array>\n\
         \t<key>$top</key>\n\
         \t<dict>\n\
         \t\t<key>root</key>\n\
         \t\t<dict><key>CF$UID</key><integer>1</integer></dict>\n\
         \t</dict>\n\
         \t<key>$version</key>\n\
         \t<integer>100000</integer>\n\
         </dict>\n\
         </plist>\n",
    );
    out.into_bytes()
}

/// Built-in sample GPX route (Cupertino short loop) for quick testing from UI.
pub const SAMPLE_GPX_CUPERTINO: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<gpx version="1.1" creator="Alumina">
  <trk>
    <name>Cupertino Loop</name>
    <trkseg>
      <trkpt lat="37.331820" lon="-122.031180"><ele>18.0</ele><time>2026-01-01T00:00:00Z</time></trkpt>
      <trkpt lat="37.332450" lon="-122.030600"><ele>19.5</ele><time>2026-01-01T00:00:05Z</time></trkpt>
      <trkpt lat="37.333100" lon="-122.029900"><ele>21.0</ele><time>2026-01-01T00:00:10Z</time></trkpt>
      <trkpt lat="37.332600" lon="-122.029100"><ele>20.0</ele><time>2026-01-01T00:00:15Z</time></trkpt>
      <trkpt lat="37.331950" lon="-122.029850"><ele>18.5</ele><time>2026-01-01T00:00:20Z</time></trkpt>
    </trkseg>
  </trk>
</gpx>"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_coordinates_and_device_capabilities() {
        let mut cfg = LocationConfig::default();
        cfg.mode = LocationMode::Fixed;
        cfg.source = LocationSource::Gps;
        assert!(cfg.validate_for_device(Device::IPhone4_1).is_ok());
        assert!(cfg.validate_for_device(Device::IPod5_1).is_err());

        cfg.source = LocationSource::Cellular;
        assert!(cfg.validate_for_device(Device::IPhone4_1).is_ok());
        assert!(cfg.validate_for_device(Device::IPod4_1).is_err());

        cfg.source = LocationSource::Wifi;
        assert!(cfg.validate_for_device(Device::IPod5_1).is_ok());

        assert!(validate_latitude(90.001).is_err());
        assert!(validate_latitude(-90.001).is_err());
        assert!(validate_longitude(180.5).is_err());
        assert!(validate_horizontal_accuracy(0.0).is_err());
        assert!(validate_vertical_accuracy(-2.0).is_err());
        assert!(validate_vertical_accuracy(-1.0).is_ok());
        assert!(validate_speed(-2.0).is_err());
        assert!(validate_speed(-1.0).is_ok());
        assert!(validate_course(361.0).is_err());
        assert!(validate_course(-1.0).is_ok());
    }

    #[test]
    fn parses_gpx_trk_rte_wpt_and_derives_course_and_speed() {
        let route = parse_gpx_xml(SAMPLE_GPX_CUPERTINO).unwrap();
        assert_eq!(route.name.as_deref(), Some("Cupertino Loop"));
        assert_eq!(route.points.len(), 5);
        assert_eq!(route.points[0].time_secs, Some(0.0));
        assert_eq!(route.points[1].time_secs, Some(5.0));
        assert!(route.points[0].speed.unwrap() > 5.0);
        let bearing = route.points[0].course.unwrap();
        assert!((20.0..60.0).contains(&bearing), "expected NE bearing, got {bearing}");

        // Waypoint-only GPX without timestamps still works.
        let wpt_xml = r#"<gpx version="1.1"><wpt lat="35.6812" lon="139.7671"><ele>12</ele></wpt></gpx>"#;
        let wpt = parse_gpx_xml(wpt_xml).unwrap();
        assert_eq!(wpt.points.len(), 1);
        assert_eq!(wpt.points[0].altitude, Some(12.0));

        // Malformed or empty GPX is rejected cleanly.
        assert!(parse_gpx_xml("<gpx></gpx>").is_err());
        assert!(parse_gpx_xml("<notgpx/>").is_err());
        assert!(parse_gpx_xml("<gpx><wpt lat=\"99\" lon=\"0\"/></gpx>").is_err());
    }

    #[test]
    fn encodes_valid_nskeyedarchiver_plist_for_locationd() {
        let fix = SimulatedFix {
            latitude: 39.9042,
            longitude: 116.4074,
            altitude: 43.0,
            horizontal_accuracy: 5.0,
            vertical_accuracy: 3.0,
            speed: 12.5,
            course: 90.0,
            cf_timestamp: 789_000_000.0,
            cl_type: 1,
        };
        let bytes = encode_cllocation_array_plist(&[fix]);
        let xml = std::str::from_utf8(&bytes).unwrap();
        let doc = roxmltree::Document::parse_with_options(
            xml,
            roxmltree::ParsingOptions {
                allow_dtd: true,
                ..Default::default()
            },
        )
        .expect("plist must be well-formed XML");
        assert_eq!(doc.root_element().tag_name().name(), "plist");
        assert!(xml.contains("NSKeyedArchiver"));
        assert!(xml.contains("kCLLocationCodingKeyCoordinateLatitude"));
        assert!(xml.contains("39.90420000"));
        assert!(xml.contains("116.40740000"));
        assert!(xml.contains("<integer>1</integer>"));
    }

    #[test]
    fn json_round_trip_and_patch_validation() {
        let mut cfg = LocationConfig::default();
        cfg.apply_json_patch(
            &json!({
                "mode": "fixed",
                "source": "wifi",
                "latitude": 31.2304,
                "longitude": 121.4737,
                "altitude": 10.5,
                "horizontal_accuracy": 25.0,
                "vertical_accuracy": 8.0,
                "speed": 4.2,
                "course": 180.0,
            }),
            Some(Device::IPod5_1),
        )
        .unwrap();
        let reloaded = LocationConfig::from_json(&cfg.to_json());
        assert_eq!(reloaded, cfg);

        // Reject GPS on iPod without mutating existing config.
        let err = cfg.apply_json_patch(&json!({"source": "gps"}), Some(Device::IPod5_1));
        assert!(err.is_err());
        assert_eq!(cfg.source, LocationSource::Wifi);
    }

    #[test]
    fn resolved_sources_map_to_verified_locationd_provider_types() {
        assert_eq!(ResolvedLocationSource::Gps.cl_location_type(), 1);
        assert_eq!(ResolvedLocationSource::Wifi.cl_location_type(), 4);
        assert_eq!(ResolvedLocationSource::Cellular.cl_location_type(), 6);
    }
}
