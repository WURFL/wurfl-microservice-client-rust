/*
 *
 * Project : WURFL Microservice 2.0 Client API
 *
 * Author(s): Andrea Castello
 *
 * Date: Sept 2021
 *
 * Copyright (c) ScientiaMobile, Inc.
 * http://www.scientiamobile.com
 */
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use reqwest::blocking::Response;

use crate::cache::Cache;
use crate::model::{CacheKeyType, CacheStats, JSONDeviceData, JSONDeviceOsVersions, JSONInfoData, JSONMakeModel, JSONModelMktName, Request, WmError};

pub const DEVICE_ID_CACHE_TYPE: &str = "dId-cache";
pub const USERAGENT_CACHE_TYPE: &str = "ua-cache";
const DEFAULT_CONTENT_TYPE: &str = "application/json";
// timeouts are in milliseconds
const DEFAULT_CONN_TIMEOUT: u64 = 10000;
const DEFAULT_RW_TIMEOUT: u64 = 60000;

/// Client that interacts with a WURFL Microservice server (be it a docker image or a AWS/Azure or GCP
/// virtual machine.
/// This client exposes device lookup methods and some "enumration" methods, such as those for getting all OS names
/// or all device brands used by the WURFL Microservice.
pub struct WmClient {
    _scheme: String,
    _host: String,
    _port: String,
    _base_uri: String,

    // These are the lists of all static or virtual that can be returned by the running wm server
    pub static_caps: Vec<String>,
    pub virtual_caps: Vec<String>,

    // Requested are used in the lookup requests, accessible via the SetRequested[...] functions
    requested_static_caps: Option<Vec<String>>,
    requested_virtual_caps: Option<Vec<String>>,
    pub important_headers: Vec<String>,
    // Internal caches
    _cache: Option<Cache>,
    // Enumeration data, downloaded on the first call. Each list and its map are in one Mutex, so that they are
    // always filled and cleared together.
    _os_data: Mutex<OsData>,
    _makes_data: Mutex<MakesData>,
    // held during the download of the enumeration data, so that concurrent first calls download it once,
    // and by the clear, so that data downloaded before a server reload is not stored after the clear
    _os_load_lock: Mutex<()>,
    _makes_load_lock: Mutex<()>,
    // load time of the WURFL file on the server: when it changes, the caches are cleared
    _ltime: Mutex<String>,
    _cache_key_type: CacheKeyType,
    _stats: StatsCounters,
    _http_client: reqwest::blocking::Client,
}

// All device OS names (sorted) and the versions of each OS. Empty when not downloaded.
#[derive(Default)]
struct OsData {
    oses: Vec<String>,
    versions: HashMap<String, Vec<String>>,
}

// All device makes (sorted) and the models of each make (sorted). Empty when not downloaded.
#[derive(Default)]
struct MakesData {
    makes: Vec<String>,
    models: HashMap<String, Vec<JSONModelMktName>>,
}

// Cache hit and miss counters. Counted only when a cache is set (see set_cache_size).
struct StatsCounters {
    ua_hits: AtomicU64,
    ua_misses: AtomicU64,
    device_id_hits: AtomicU64,
    device_id_misses: AtomicU64,
    last_reset: Mutex<SystemTime>,
}

impl StatsCounters {
    fn new() -> StatsCounters {
        StatsCounters {
            ua_hits: AtomicU64::new(0),
            ua_misses: AtomicU64::new(0),
            device_id_hits: AtomicU64::new(0),
            device_id_misses: AtomicU64::new(0),
            last_reset: Mutex::new(SystemTime::now()),
        }
    }

    fn count(&self, cache_type: &str, hit: bool) {
        let counter = match (cache_type == DEVICE_ID_CACHE_TYPE, hit) {
            (false, true) => &self.ua_hits,
            (false, false) => &self.ua_misses,
            (true, true) => &self.device_id_hits,
            (true, false) => &self.device_id_misses,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

// Separator between header values in a cache key. It cannot be part of a header value.
const CACHE_KEY_SEPARATOR: char = '\0';

impl WmClient {
    /// Creates a new instance of the WURFL microservice client.
    /// Basic usage:
    /// ```no_run
    /// use wmclient::WmClient;
    /// let client = WmClient::new("http", "localhost", "8080", "");
    /// ```
    ///
    /// `scheme` must be "http" or "https". `base_uri` is an optional path prefix of the server; leading and trailing
    /// "/" are ignored ("wm", "/wm" and "/wm/" are the same).
    pub fn new(scheme: &str, host: &str, port: &str, base_uri: &str) -> Result<WmClient, WmError> {
        const ERR_PREFIX: &str = "Unable to create WURFL Microservice client";
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return Err(WmError { msg: format!("{}: unsupported scheme '{}', use http or https", ERR_PREFIX, scheme) });
        }
        let st_cap = vec![];
        let req_st_cap = vec![];
        let req_v_cap = vec![];
        let v_cap = vec![];
        let i_h = vec![];

        let http_client = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_millis(DEFAULT_CONN_TIMEOUT))
            .timeout(Duration::from_millis(DEFAULT_RW_TIMEOUT))
            .pool_max_idle_per_host(100)
            .build()?;

        let mut wm_client = WmClient {
            _scheme: scheme.to_string(),
            _host: host.to_string(),
            _port: port.to_string(),
            _base_uri: base_uri.trim_matches('/').to_string(),
            static_caps: st_cap,
            virtual_caps: v_cap,
            requested_static_caps: Some(req_st_cap),
            requested_virtual_caps: Some(req_v_cap),
            important_headers: i_h,
            _cache: None,
            _os_data: Mutex::new(OsData::default()),
            _makes_data: Mutex::new(MakesData::default()),
            _os_load_lock: Mutex::new(()),
            _makes_load_lock: Mutex::new(()),
            _ltime: Mutex::new("0".to_string()),
            _cache_key_type: CacheKeyType::default(),
            _stats: StatsCounters::new(),
            _http_client: http_client,
        };

        // get_info also stores the server ltime
        match wm_client.get_info() {
            Ok(info) => {
                wm_client.important_headers = info.important_headers.clone();
                wm_client.static_caps = info.static_caps.clone();
                wm_client.static_caps.sort();
                wm_client.virtual_caps = info.virtual_caps.clone();
                wm_client.virtual_caps.sort();
                Ok(wm_client)
            }
            Err(e) => Err(WmError { msg: format!("{}: unable to get info from WM server: {}", ERR_PREFIX, e.msg) }),
        }
    }

    /// Returns the version of this Rust client API
    pub fn get_api_version(&self) -> &str {
        "0.3.1"
    }

    /// sets the overall HTTP timeout in milliseconds
    pub fn set_http_timeout(&mut self, conn_timeout: u64, rw_timeout: u64) {
        let http_client = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_millis(conn_timeout))
            .timeout(Duration::from_millis(rw_timeout))
            .pool_max_idle_per_host(100)
            .build();

        if http_client.is_ok() {
            self._http_client = http_client.unwrap();
        }
    }

    /// returns true if WURFL microservice exposes the static capability with name `cap_name`, false otherwise
    pub fn has_static_capability(&self, cap_name: &str) -> bool {
        return self.static_caps.contains(&cap_name.to_string());
    }

    /// returns true if WURFL microservice exposes the virtual capability with name `cap_name`, false otherwise
    pub fn has_virtual_capability(&self, vcap_name: &str) -> bool {
        return self.virtual_caps.contains(&vcap_name.to_string());
    }

    /// Returns a struct containing info about the running WURFL Microservice server to which this client is connected
    /// Basic usage:
    /// ```no_run
    /// use wmclient::WmClient;
    /// let client = WmClient::new("http", "localhost", "8080", "");
    /// let info_res = client.unwrap().get_info();
    ///     if info_res.is_err(){
    ///         // handle error...
    ///     }
    ///     let info = info_res.unwrap();
    ///     println!("Server version: {}", info.wm_version);
    ///     println!("WURFL API version: {}", info.wurfl_api_version);
    ///     println!("WURFL file info: {}", info.wurfl_info);
    /// ```
    /// If the server reports that it loaded the WURFL file again, the client caches are cleared.
    pub fn get_info(&self) -> Result<JSONInfoData, WmError> {
        let ltime_before = lock_any(&self._ltime).clone();
        let response = self.internal_get("/v2/getinfo/json")?;

        let info_res = response.json::<JSONInfoData>();
        if info_res.is_ok() {
            let info = info_res.unwrap();
            self._sync_ltime(ltime_before.as_str(), info.ltime.as_str(), || {});
            return Ok(info);
        } else {
            let serde_err = info_res.err();
            if serde_err.is_some() {
                return Err(WmError { msg: serde_err.unwrap().to_string() });
            } else {
                return Err(WmError { msg: "Unable to parse JSON response".to_string() });
            }
        }
    }

    /// lookup_useragent - Searches WURFL device data using the given user-agent for detection.
    /// Passing an empty string as user-agent will return a "generic" device.
    /// The returned device is a copy of the cached one: see `lookup_useragent_shared` to avoid the copy.
    pub fn lookup_useragent(&self, user_agent: String) -> Result<JSONDeviceData, WmError> {
        self.lookup_useragent_shared(user_agent).map(unshare)
    }

    /// Same as `lookup_useragent`, but the device is returned as a shared `Arc` and is not copied from the cache.
    /// With many capabilities (the default is all of them) this makes a cache hit much faster.
    pub fn lookup_useragent_shared(&self, user_agent: String) -> Result<Arc<JSONDeviceData>, WmError> {
        let cache_key = self._cache_key(|name| if name == "User-Agent" { Some(user_agent.as_str()) } else { None });
        if let Some(device) = self._cache_get(USERAGENT_CACHE_TYPE, cache_key.as_str()) {
            return Ok(device);
        }

        let mut headers = HashMap::with_capacity(1);
        headers.insert("User-Agent".to_string(), user_agent);
        let json_request = Request::new(Some(headers),
                                        self.requested_static_caps.clone(),
                                        self.requested_virtual_caps.clone(), None);
        self._internal_lookup(json_request, "/v2/lookupuseragent/json", USERAGENT_CACHE_TYPE, cache_key)
    }

    /// lookup_device_id - Searches WURFL device data using its wurfl_id value.
    /// Passing an empty or not existing wurfl_id value will make client return a WmError
    /// The returned device is a copy of the cached one: see `lookup_device_id_shared` to avoid the copy.
    pub fn lookup_device_id(&self, device_id: String) -> Result<JSONDeviceData, WmError> {
        self.lookup_device_id_shared(device_id).map(unshare)
    }

    /// Same as `lookup_device_id`, but the device is returned as a shared `Arc` and is not copied from the cache.
    pub fn lookup_device_id_shared(&self, device_id: String) -> Result<Arc<JSONDeviceData>, WmError> {
        if let Some(device) = self._cache_get(DEVICE_ID_CACHE_TYPE, device_id.as_str()) {
            return Ok(device);
        }

        let json_request = Request::new(None,
                                        self.requested_static_caps.clone(),
                                        self.requested_virtual_caps.clone(), Some(device_id.clone()));
        self._internal_lookup(json_request, "/v2/lookupdeviceid/json", DEVICE_ID_CACHE_TYPE, device_id)
    }

    /// lookup_headers - Performs a device detection based on HTTP request headers that can be passed in any data structures that implement the
    /// `IntoIterator` trait (for example: HashMap or Hyper framework HeaderMap.
    /// Header names are case-insensitive. A header value that is not valid UTF-8 is converted with
    /// `String::from_utf8_lossy`.
    /// The returned device is a copy of the cached one: see `lookup_headers_shared` to avoid the copy.
    pub fn lookup_headers<U, V, T: IntoIterator<Item=(U, V)>>(&self, in_headers: T) -> Result<JSONDeviceData, WmError> where
        U: ToString,
        V: AsRef<[u8]> {
        self.lookup_headers_shared(in_headers).map(unshare)
    }

    /// Same as `lookup_headers`, but the device is returned as a shared `Arc` and is not copied from the cache.
    pub fn lookup_headers_shared<U, V, T: IntoIterator<Item=(U, V)>>(&self, in_headers: T) -> Result<Arc<JSONDeviceData>, WmError> where
        U: ToString,
        V: AsRef<[u8]> {
        // Keep only the headers the server uses, with their name cased as the server sends it.
        // One slot for each important header; a later header with the same name replaces an earlier one.
        let mut values: Vec<Option<String>> = vec![None; self.important_headers.len()];
        for (key, value) in in_headers {
            let name = key.to_string();
            if let Some(i) = self.important_headers.iter().position(|ih| ih.eq_ignore_ascii_case(name.as_str())) {
                values[i] = Some(String::from_utf8_lossy(value.as_ref()).into_owned());
            }
        }
        let value_of = |i: usize| values[i].as_deref().filter(|v| !v.is_empty());

        let ihs = &self.important_headers;
        let cache_key = self._cache_key(|name| ihs.iter().position(|ih| ih == name).and_then(value_of));
        if let Some(device) = self._cache_get(USERAGENT_CACHE_TYPE, cache_key.as_str()) {
            return Ok(device);
        }

        let mut headers: HashMap<String, String> = HashMap::new();
        for (i, ih_name) in self.important_headers.iter().enumerate() {
            if let Some(v) = value_of(i) {
                headers.insert(ih_name.to_string(), v.to_string());
            }
        }
        let request = Request::new(Some(headers), self.requested_static_caps.clone(), self.requested_virtual_caps.clone(), None);
        self._internal_lookup(request, "/v2/lookuprequest/json", USERAGENT_CACHE_TYPE, cache_key)
    }

    /// Sets how the key of the user-agent (headers) cache is built. Default: `CacheKeyType::Plain`.
    /// - `Plain`: fastest lookups, more memory (each entry holds the full header text).
    /// - `Md5Hashed`: fixed 32-character keys, less memory with long headers, slower lookups (MD5 for each lookup).
    ///
    /// Changing the key type clears the caches.
    pub fn set_cache_type(&mut self, key_type: CacheKeyType) {
        self._cache_key_type = key_type;
        self.clear_caches();
    }

    /// Returns the cache hit and miss counters since the client was created or since the last
    /// `reset_cache_stats`. Lookups are counted only when a cache is set (see `set_cache_size`).
    pub fn get_cache_stats(&self) -> CacheStats {
        CacheStats {
            ua_hits: self._stats.ua_hits.load(Ordering::Relaxed),
            ua_misses: self._stats.ua_misses.load(Ordering::Relaxed),
            device_id_hits: self._stats.device_id_hits.load(Ordering::Relaxed),
            device_id_misses: self._stats.device_id_misses.load(Ordering::Relaxed),
            last_reset: *lock_any(&self._stats.last_reset),
        }
    }

    /// Sets the cache hit and miss counters to zero. The cache content does not change.
    pub fn reset_cache_stats(&self) {
        let mut last_reset = lock_any(&self._stats.last_reset);
        self._stats.ua_hits.store(0, Ordering::Relaxed);
        self._stats.ua_misses.store(0, Ordering::Relaxed);
        self._stats.device_id_hits.store(0, Ordering::Relaxed);
        self._stats.device_id_misses.store(0, Ordering::Relaxed);
        *last_reset = SystemTime::now();
    }

    /// Returns the cache key type in use. See `set_cache_type`.
    pub fn get_cache_type(&self) -> CacheKeyType {
        self._cache_key_type
    }

    /// Clear all the caches in this client
    pub fn clear_caches(&mut self) {
        self._clear_lookup_caches();
        self._clear_enumeration_data();
    }

    // Clears the caches of the lookups (headers -> device, WURFL ID -> device).
    fn _clear_lookup_caches(&self) {
        if let Some(cache) = self._cache.as_ref() {
            cache.clear();
        }
    }

    // Clears the enumeration data. It waits for a running download: data downloaded before a server reload must
    // not be stored after the clear. A poisoned lock is used anyway: the data is cleared, so nothing half written stays.
    fn _clear_enumeration_data(&self) {
        {
            let _loading = lock_any(&self._os_load_lock);
            *lock_any(&self._os_data) = OsData::default();
        }
        let _loading = lock_any(&self._makes_load_lock);
        *lock_any(&self._makes_data) = MakesData::default();
    }

    /// Sets the new cache size. Changing cache size will result in a cache purge.
    /// The size applies to the user-agent (headers) cache; the device-id cache has a fixed size of 20000 entries.
    /// The cache key type set with `set_cache_type` is kept.
    pub fn set_cache_size(&mut self, ua_max_entries: usize) {
        self._cache = Some(Cache::new(ua_max_entries));
    }

    fn _create_url(&self, path: &str) -> String {
        if !self._base_uri.is_empty() {
            return format!("{}://{}:{}/{}{}", self._scheme.as_str(), self._host.as_str(), self._port.as_str(), self._base_uri.as_str(), path);
        }
        return format!("{}://{}:{}{}", self._scheme.as_str(), self._host.as_str(), self._port.as_str(), path);
    }

    // Cache key of the user-agent (headers) cache. `value_of` returns the value of a header from its name as the
    // server sends it in important_headers. The values are taken in important_headers order, each one followed by a
    // separator, so that ("ab", "c") and ("a", "bc") give different keys. A missing header and an empty one are equal.
    fn _cache_key<'a, F: Fn(&str) -> Option<&'a str>>(&self, value_of: F) -> String {
        let mut key = String::with_capacity(256);
        for hname in &self.important_headers {
            if let Some(v) = value_of(hname.as_str()) {
                key.push_str(v);
            }
            key.push(CACHE_KEY_SEPARATOR);
        }
        match self._cache_key_type {
            CacheKeyType::Plain => key,
            CacheKeyType::Md5Hashed => format!("{:x}", md5::compute(key.as_bytes())),
        }
    }

    // Cache key for a header map (header names cased as the server sends them in important_headers).
    #[cfg(test)]
    fn _get_user_agent_cache_key(&self, headers: &HashMap<String, String>) -> String {
        self._cache_key(|name| headers.get(name).map(|v| v.as_str()))
    }

    fn _cache_get(&self, cache_type: &str, key: &str) -> Option<Arc<JSONDeviceData>> {
        let cache = self._cache.as_ref()?;
        let device = cache.get_shared(cache_type, key);
        self._stats.count(cache_type, device.is_some());
        device
    }

    fn _cache_put(&self, cache_type: &str, key: String, device: &Arc<JSONDeviceData>) {
        if let Some(cache) = self._cache.as_ref() {
            cache.put_shared(cache_type, key, Arc::clone(device));
        }
    }

    fn get_wm_client_user_agent(&self) -> String {
        let mut ua = String::new();
        ua = ua + "rust-wmclient-api-" + self.get_api_version();
        return ua;
    }

    /// set_requested_static_capabilities - set list of standard static capabilities to return with the detected device.
    /// A device struct returned by the client may have up to 500 capabilities. This method is used mainly to limit the returned static capabilities to the ones you
    /// really need.
    pub fn set_requested_static_capabilities(&mut self, cap_list: Option<Vec<&str>>) {
        if cap_list.is_none() {
            self.requested_static_caps = None;
            self.clear_caches();
            return;
        }

        let mut cap_names: Vec<String> = vec![];
        for name in cap_list.unwrap() {
            if self.has_static_capability(name) {
                cap_names.push(name.to_string());
            }
        }
        if cap_names.len() > 0 {
            self.requested_static_caps = Some(cap_names);
            self.clear_caches();
        }
    }

    /// set_requested_virtual_capabilities - set list of standard virtual capabilities to return with the detected device.
    /// A device struct returned by the client may have up to 500 capabilities. This method is used mainly to limit the returned virtual capabilities to the ones you
    /// really need.
    pub fn set_requested_virtual_capabilities(&mut self, vcap_list: Option<Vec<&str>>) {
        if vcap_list.is_none() {
            self.requested_virtual_caps = None;
            self.clear_caches();
            return;
        }

        let mut virtual_cap_names: Vec<String> = vec![];
        for name in vcap_list.unwrap() {
            if self.has_virtual_capability(name) {
                virtual_cap_names.push(name.to_string());
            }
        }
        if virtual_cap_names.len() > 0 {
            self.requested_virtual_caps = Some(virtual_cap_names);
            self.clear_caches();
        }
    }

    /// set_requested_capabilities - set list of standard capabilities to return with the detected device.
    /// Using this method you don't have to know if the requested capability is either static or virtual, the method
    /// assigns the capability to the set it belongs.
    pub fn set_requested_capabilities(&mut self, cap_list: Option<Vec<&str>>) {
        if cap_list.is_none() {
            self.requested_static_caps = None;
            self.requested_virtual_caps = None;
            self.clear_caches();
            return;
        }

        let mut cap_names: Vec<String> = vec![];
        let mut vcap_names: Vec<String> = vec![];
        for name in cap_list.unwrap() {
            if self.has_static_capability(name) {
                cap_names.push(name.to_string());
            } else if self.has_virtual_capability(name) {
                vcap_names.push(name.to_string());
            }
        }

        self.requested_static_caps = Some(cap_names);
        self.requested_virtual_caps = Some(vcap_names);
        self.clear_caches();
    }

    // Sends a lookup request and stores the device in the cache `cache_type` with `cache_key`. A response with an
    // HTTP error status or with a server error message is returned as WmError and is not cached.
    fn _internal_lookup(&self, request: Request, path: &str, cache_type: &str, cache_key: String) -> Result<Arc<JSONDeviceData>, WmError> {
        let url = self._create_url(path);
        let ltime_before = lock_any(&self._ltime).clone();

        let response = self._http_client.post(url.as_str())
            .header("Content-type", DEFAULT_CONTENT_TYPE)
            .header("User-Agent", self.get_wm_client_user_agent().as_str())
            .json(&request)
            .send()?;
        let response = check_status(response)?;

        let device = response.json::<JSONDeviceData>()?;
        if !device.error.is_empty() {
            return Err(WmError { msg: device.error });
        }
        let device = Arc::new(device);
        self._sync_ltime(ltime_before.as_str(), device.ltime.as_str(), || self._cache_put(cache_type, cache_key, &device));
        Ok(device)
    }

    // Compares the ltime of a server reply with the ltime of the client, and clears the caches when the server has
    // loaded a new WURFL file. `ltime_before` is the client ltime when the request was sent.
    // - same ltime (or none in the reply): the reply is current, `put` runs;
    // - other ltime, client ltime not changed during the request: the server loaded a new WURFL file. The client
    //   takes the new ltime, clears the caches, then `put` runs;
    // - other ltime, client ltime changed during the request: the reply was made with an older WURFL file than the
    //   one the client knows now. Nothing changes and `put` does not run.
    // `put` runs with the client ltime locked, so no clear from another thread can come between the check and `put`.
    // The ltime is not compared as a date, because its format is not part of the server API.
    fn _sync_ltime<F: FnOnce()>(&self, ltime_before: &str, reply_ltime: &str, put: F) {
        let mut current = lock_any(&self._ltime);
        if reply_ltime.is_empty() || *current == reply_ltime {
            put();
            return;
        }
        if *current != ltime_before {
            return;
        }
        *current = reply_ltime.to_string();
        self._clear_lookup_caches();
        put();
        drop(current);
        // not under the ltime lock: this clear can wait for an enumeration download
        self._clear_enumeration_data();
    }

    /// get_actual_cache_sizes returns the values of cache size. The first value being the device-id based cache, the second value being
    /// the size of the headers-based one
    pub fn get_actual_cache_sizes(&self) -> (usize, usize) {
        if self._cache.is_some() {
            return self._cache.as_ref().unwrap().get_actual_sizes();
        }
        return (0, 0);
    }

    /// get_all_oses returns a `Vec<String>` of all devices device_os capabilities in WM server
    pub fn get_all_oses(&self) -> Result<Vec<String>, WmError> {
        self._read_os_data(|data| data.oses.clone())
    }

    /// Return a `Vec<String>` containing all the versions for the given `os_name`.
    /// It returns a WmError i case the given `os_name` does not exist
    pub fn get_all_versions_for_os(&self, os_name: &str) -> Result<Vec<String>, WmError> {
        let versions = self._read_os_data(|data| data.versions.get(os_name).cloned())?;
        match versions {
            Some(versions) => {
                let mut os_versions: Vec<String> = versions.into_iter().filter(|v| !v.is_empty()).collect();
                os_versions.sort();
                Ok(os_versions)
            }
            None => Err(WmError { msg: format!("Error getting data from WM server: {} does not exist or has no versions", os_name) }),
        }
    }

    /// Returns the list of all device manufacturers in WURFL Microservice
    pub fn get_all_device_makes(&self) -> Result<Vec<String>, WmError> {
        self._read_makes_data(|data| data.makes.clone())
    }

    /// Returns a list of structs that hold data about model a device and marketing names for the given `brand_name`.
    /// The method returns a WmError in case the `brand_name` does not exist.
    pub fn get_all_devices_for_make(&self, brand_name: String) -> Result<Vec<JSONModelMktName>, WmError> {
        let copy = |models: &Vec<JSONModelMktName>| models.iter()
            .map(|m| JSONModelMktName { model_name: m.model_name.clone(), marketing_name: m.marketing_name.clone() })
            .collect::<Vec<_>>();
        match self._read_makes_data(|data| data.models.get(brand_name.as_str()).map(copy))? {
            Some(models) => Ok(models),
            None => Err(WmError { msg: format!("Error getting data from WM server: brand {} does not exist or has no devices", brand_name) }),
        }
    }

    // Reads the OS data with `read`, after a download if it is not loaded yet. `read` runs on the data that is stored
    // or on the data just downloaded, never on data emptied by a clear from another thread.
    fn _read_os_data<T, F: Fn(&OsData) -> T>(&self, read: F) -> Result<T, WmError> {
        {
            let data = lock_any(&self._os_data);
            if !data.oses.is_empty() {
                return Ok(read(&data));
            }
        }
        // one download at a time: a thread that waits here finds the data loaded by the thread before it
        let _loading = lock_any(&self._os_load_lock);
        {
            let data = lock_any(&self._os_data);
            if !data.oses.is_empty() {
                return Ok(read(&data));
            }
        }
        let downloaded = self._download_os_data()?;
        let result = read(&downloaded);
        *lock_any(&self._os_data) = downloaded;
        Ok(result)
    }

    // Same as _read_os_data, for the makes data.
    fn _read_makes_data<T, F: Fn(&MakesData) -> T>(&self, read: F) -> Result<T, WmError> {
        {
            let data = lock_any(&self._makes_data);
            if !data.makes.is_empty() {
                return Ok(read(&data));
            }
        }
        let _loading = lock_any(&self._makes_load_lock);
        {
            let data = lock_any(&self._makes_data);
            if !data.makes.is_empty() {
                return Ok(read(&data));
            }
        }
        let downloaded = self._download_makes_data()?;
        let result = read(&downloaded);
        *lock_any(&self._makes_data) = downloaded;
        Ok(result)
    }

    // Downloads all the (OS name, OS version) pairs and groups the versions by OS name.
    fn _download_os_data(&self) -> Result<OsData, WmError> {
        let response = self.internal_get("/v2/alldeviceosversions/json")?;
        let text = response.text().map_err(|e| WmError { msg: format!("Could not read device OS data {} ", e) })?;
        let pairs = serde_json::from_str::<Vec<JSONDeviceOsVersions>>(text.as_str())
            .map_err(|e| WmError { msg: format!("Could not parse device OS data {} ", e) })?;

        let mut data = OsData::default();
        for pair in pairs {
            data.versions.entry(pair.device_os).or_default().push(pair.device_os_version);
        }
        data.oses = data.versions.keys().cloned().collect();
        data.oses.sort();
        Ok(data)
    }

    // Downloads all the (make, model, marketing name) items and groups the models by make.
    fn _download_makes_data(&self) -> Result<MakesData, WmError> {
        let response = self.internal_get("/v2/alldevices/json")?;
        let text = response.text().map_err(|e| WmError { msg: format!("Could not parse device makes data {} ", e) })?;
        let make_models = serde_json::from_str::<Vec<JSONMakeModel>>(text.as_str())
            .map_err(|e| WmError { msg: format!("Could not parse device makes data {} ", e) })?;

        let mut data = MakesData::default();
        for make_model in make_models {
            data.models.entry(make_model.brand_name).or_default().push(JSONModelMktName {
                model_name: make_model.model_name,
                marketing_name: make_model.marketing_name.unwrap_or_default(),
            });
        }
        for models in data.models.values_mut() {
            models.sort();
        }
        data.makes = data.models.keys().cloned().collect();
        data.makes.sort();
        Ok(data)
    }

    fn internal_get(&self, path: &str) -> Result<Response, WmError> {
        let full_url = self._create_url(path);
        let response = self._http_client.get(full_url.as_str())
            .header("content-type", DEFAULT_CONTENT_TYPE)
            .header("User-Agent", self.get_wm_client_user_agent())
            .send()?;
        check_status(response)
    }
}


// Returns the copy of a shared device: no copy when nobody else holds it (no cache), one copy otherwise.
fn unshare(device: Arc<JSONDeviceData>) -> JSONDeviceData {
    Arc::try_unwrap(device).unwrap_or_else(|shared| (*shared).clone())
}

// Locks a mutex, also when a thread panicked while it held the lock.
fn lock_any<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// Turns an HTTP error status into a WmError that names the status and the request path.
fn check_status(response: Response) -> Result<Response, WmError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let path = response.url().path().to_string();
    let body = response.text().unwrap_or_default();
    Err(WmError { msg: format!("Error getting data from WM server: HTTP status {} for {} {}", status, path, body.trim()) })
}

// Tests that use private items of WmClient. Compiled only for `cargo test`.
#[cfg(test)]
#[path = "wmclient_internal_test.rs"]
mod internal_test;
#[cfg(test)]
#[path = "wmclient_stub_test.rs"]
mod stub_test;
