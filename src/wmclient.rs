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
    // Maps concat headers (mainly UA) -> JSONDeviceData
    // Stores the result of time consuming call getAllMakeModel
    _make_models: Mutex<Vec<JSONMakeModel>>,
    // List of device manufacturers
    _device_makes: Mutex<Vec<String>>,
    _device_makes_map: Mutex<HashMap<String, Vec<JSONModelMktName>>>,
    // Map that associates os name to JSONDeviceOsVersions objects
    _device_os_versions_map: Mutex<HashMap<String, Vec<String>>>,
    // List of all device OSes
    _device_oses: Mutex<Vec<String>>,
    // held during the download of the enumeration data, so that concurrent first calls download it once
    _os_load_lock: Mutex<()>,
    _makes_load_lock: Mutex<()>,
    // load time of the WURFL file on the server: when it changes, the caches are cleared
    _ltime: Mutex<String>,
    _cache_key_type: CacheKeyType,
    _stats: StatsCounters,
    _http_client: reqwest::blocking::Client,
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
        let mk_md = vec![];
        let d_mk = vec![];
        let d_mm = HashMap::new();
        let d_ovm = HashMap::new();
        let d_oses = vec![];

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
            _make_models: Mutex::new(mk_md),
            _device_makes: Mutex::new(d_mk),
            _device_makes_map: Mutex::new(d_mm),
            _device_os_versions_map: Mutex::new(d_ovm),
            _device_oses: Mutex::new(d_oses),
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
        "0.3.0"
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
        let response = self.internal_get("/v2/getinfo/json")?;

        let info_res = response.json::<JSONInfoData>();
        if info_res.is_ok() {
            let info = info_res.unwrap();
            self._clear_caches_if_needed(info.ltime.as_str());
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
        let device = Arc::new(self._internal_lookup(json_request, "/v2/lookupuseragent/json")?);
        self._cache_put(USERAGENT_CACHE_TYPE, cache_key, &device);
        Ok(device)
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
        let device = Arc::new(self._internal_lookup(json_request, "/v2/lookupdeviceid/json")?);
        self._cache_put(DEVICE_ID_CACHE_TYPE, device_id, &device);
        Ok(device)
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
        let device = Arc::new(self._internal_lookup(request, "/v2/lookuprequest/json")?);
        self._cache_put(USERAGENT_CACHE_TYPE, cache_key, &device);
        Ok(device)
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
        self._clear_all_caches();
    }

    // Clears the lookup caches and the enumeration data. Needs only &self, so that get_info can call it.
    fn _clear_all_caches(&self) {
        // This one clears the caches that associates headers to devices and WURFL IDs to devices
        if let Some(cache) = self._cache.as_ref() {
            cache.clear();
        }

        // the following calls clear frequently used "enumeration fields" which is very time consuming
        // to download every time. A poisoned lock is used anyway: the data is cleared, so nothing half written stays.
        lock_any(&self._make_models).clear();
        lock_any(&self._device_makes).clear();
        lock_any(&self._device_makes_map).clear();
        lock_any(&self._device_oses).clear();
        lock_any(&self._device_os_versions_map).clear();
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

    // Sends a lookup request. A response with an HTTP error status or with a server error message is returned as
    // WmError. When the response carries a new ltime, the caches are cleared before the caller stores the result.
    fn _internal_lookup(&self, request: Request, path: &str) -> Result<JSONDeviceData, WmError> {
        let url = self._create_url(path);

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
        // check if server WURFL.xml has been updated and, if so, clear caches
        self._clear_caches_if_needed(device.ltime.as_str());
        Ok(device)
    }

    fn _clear_caches_if_needed(&self, ltime: &str) {
        if ltime.is_empty() {
            return;
        }
        let mut current = lock_any(&self._ltime);
        if *current != ltime {
            *current = ltime.to_string();
            drop(current);
            self._clear_all_caches();
        }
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
        let os_data = self._load_device_os_data();
        if os_data.is_some() {
            let wm_err = os_data.unwrap();
            return Err(wm_err);
        }

        let os_guard = self._device_oses.lock();
        if os_guard.is_ok() {
            let vec = os_guard.unwrap();
            let ret_val = vec.to_vec();
            return Ok(ret_val);
        } else {
            let guard_err = os_guard.err().unwrap();
            return Err(WmError { msg: format!("Cannot retrieve device OS list: {}", guard_err.to_string()) });
        }
    }

    /// Return a `Vec<String>` containing all the versions for the given `os_name`.
    /// It returns a WmError i case the given `os_name` does not exist
    pub fn get_all_versions_for_os(&self, os_name: &str) -> Result<Vec<String>, WmError> {
        let mut os_versions: Vec<String> = Vec::new();
        let os_data = self._load_device_os_data();
        if os_data.is_some() {
            let wm_err = os_data.unwrap();
            return Err(wm_err);
        }

        let os_ver_map_guard = self._device_os_versions_map.lock();
        if os_ver_map_guard.is_ok() {
            let os_ver_map = os_ver_map_guard.unwrap();
            if os_ver_map.contains_key(os_name) {
                let os_vers_from_map = os_ver_map.get(os_name).unwrap();
                for val in os_vers_from_map {
                    if "" != val.as_str() {
                        os_versions.push(val.to_string());
                    }
                }
                os_versions.sort();
                Ok(os_versions)
            } else {
                Err(WmError { msg: format!("Error getting data from WM server: {} does not exist or has no versions", os_name) })
            }
        } else {
            let guard_err = os_ver_map_guard.err().unwrap();
            Err(WmError { msg: format!("Cannot retrieve device OS versions list: {}", guard_err.to_string()) })
        }
    }

    /// Returns the list of all device manufacturers in WURFL Microservice
    pub fn get_all_device_makes(&self) -> Result<Vec<String>, WmError> {
        let makes_data = self._load_device_makes_data();
        if makes_data.is_some() {
            let wm_err = makes_data.unwrap();
            return Err(wm_err);
        }

        let guard = self._device_makes.lock();
        if guard.is_ok() {
            let vec = guard.unwrap();
            let ret_val = vec.to_vec();
            return Ok(ret_val);
        } else {
            let guard_err = guard.err().unwrap();
            return Err(WmError { msg: format!("Cannot retrieve device makes list: {}", guard_err.to_string()) });
        }
    }

    /// Returns a list of structs that hold data about model a device and marketing names for the given `brand_name`.
    /// The method returns a WmError in case the `brand_name` does not exist.
    pub fn get_all_devices_for_make(&self, brand_name: String) -> Result<Vec<JSONModelMktName>, WmError> {
        let makes_data = self._load_device_makes_data();
        if makes_data.is_some() {
            let wm_err = makes_data.unwrap();
            return Err(wm_err);
        }

        let guard = self._device_makes_map.lock();
        if guard.is_ok() {
            let device_makes_map = guard.unwrap();
            let vec_opt = device_makes_map.get(brand_name.as_str());
            if vec_opt.is_some() {
                let mut ret_vec: Vec<JSONModelMktName> = Vec::new();
                let md_mk_vec = vec_opt.unwrap();
                for md_mk in md_mk_vec {
                    let md_mk_copy = JSONModelMktName {
                        model_name: md_mk.model_name.to_string(),
                        marketing_name: md_mk.marketing_name.to_string(),
                    };
                    ret_vec.push(md_mk_copy);
                }
                return Ok(ret_vec);
            } else {
                return Err(WmError { msg: format!("Error getting data from WM server: brand {} does not exist or has no devices", brand_name) });
            }
        } else {
            let guard_err = guard.err();
            return Err(WmError { msg: format!("Error getting data from WM server: {}", guard_err.unwrap().to_string()) });
        }
    }

    fn _load_device_os_data(&self) -> Option<WmError> {
        if !lock_any(&self._device_oses).is_empty() {
            return None;
        }
        // one download at a time: a thread that waits here finds the data loaded by the thread before it
        let _loading = lock_any(&self._os_load_lock);
        if !lock_any(&self._device_oses).is_empty() {
            return None;
        }

        // this struct is a vector holding pairs of os name ("Android") and version ("10.0")
        let os_version_pairs: Vec<JSONDeviceOsVersions>;

        let result = self.internal_get("/v2/alldeviceosversions/json");
        match result {
            Ok(res) => {
                match res.text() {
                    Ok(os_vers_str) => {
                        match serde_json::from_str::<Vec<JSONDeviceOsVersions>>(os_vers_str.as_str()) {
                            Ok(pairs) => os_version_pairs = pairs,
                            Err(e) => return Some(WmError { msg: format!("Could not parse device OS data {} ", e) }),
                        }
                    }
                    Err(e) => return Some(WmError { msg: format!("Could not read device OS data {} ", e) }),
                }
            } // If we are here, something went wrong during download
            Err(wm_err) => {
                return Some(wm_err);
            }
        }

        // If we are here, data download succeeded, now let's create the data structure that we'll use to return OS and version enumerations.
        // this is a map that binds each OS name to a vector of their versions
        let mut ov_map: HashMap<String, Vec<String>> = HashMap::new();

        // we'll now check if an OS name has already been added to this map,
        // if not, we'll create a vector to hold the OS versions and add it to the map together with its OS name as key.
        // If OS name exists in the map, we just get the vector to which is associated and just add the os version value to the vector.
        // Version number are guaranteed to be unique for each OS name.
        for ov_item in os_version_pairs {
            if !ov_map.contains_key(ov_item.device_os.as_str()) {
                let mut ov: Vec<String> = Vec::new();
                ov.push(ov_item.device_os_version.clone());
                ov_map.insert(ov_item.device_os, ov.clone());
            } else {
                // we need to the get the vec as mutable to add an item to it
                let ov_vec_opt = ov_map.get_mut(ov_item.device_os.as_str());
                let ov_vec = ov_vec_opt.unwrap();
                ov_vec.push(ov_item.device_os_version);
            }
        }

        // we now use the keys of the map (all OSes) to fill the OSes vector
        let mut os_vec = lock_any(&self._device_oses);
        os_vec.clear();
        let keys = ov_map.keys();
        for k in keys {
            os_vec.push(k.to_string());
        }
        os_vec.sort();

        // fill the wm client field with the results of the previous process
        let mut dev_os_ver_map = lock_any(&self._device_os_versions_map);
        dev_os_ver_map.clear();
        dev_os_ver_map.extend(ov_map);
        return None;
    }

    fn internal_get(&self, path: &str) -> Result<Response, WmError> {
        let full_url = self._create_url(path);
        let response = self._http_client.get(full_url.as_str())
            .header("content-type", DEFAULT_CONTENT_TYPE)
            .header("User-Agent", self.get_wm_client_user_agent())
            .send()?;
        check_status(response)
    }

    fn _load_device_makes_data(&self) -> Option<WmError> {
        // We lock the shared makeModel cache
        if !lock_any(&self._device_makes).is_empty() {
            // cache has already been loaded or refreshed, return None
            return None;
        }
        // one download at a time: a thread that waits here finds the data loaded by the thread before it
        let _loading = lock_any(&self._makes_load_lock);
        if !lock_any(&self._device_makes).is_empty() {
            return None;
        }

        let mk_models: Vec<JSONMakeModel>;
        let all_devices_res = self.internal_get("/v2/alldevices/json");
        match all_devices_res {
            Ok(res) => {
                let res_string = res.text();
                if res_string.is_ok() {
                    let _res: Result<Vec<JSONMakeModel>, serde_json::Error> = serde_json::from_str(res_string.unwrap().as_str());
                    if _res.is_ok() {
                        mk_models = _res.unwrap();
                    } else {
                        return Some(WmError { msg: format!("Could not parse device makes data {} ", _res.err().unwrap().to_string()) });
                    }
                } else {
                    let err = res_string.err();
                    return Some(WmError { msg: format!("Could not parse device makes data {} ", err.unwrap().to_string()) });
                }
            }
            Err(wm_err) => {
                return Some(wm_err);
            }
        }

        let mut dev_makes_map: HashMap<String, Vec<JSONModelMktName>> = HashMap::new();
        for make_model in mk_models {
            let mut marketing_name = "".to_string();
            if make_model.marketing_name.is_some() {
                marketing_name = make_model.marketing_name.unwrap();
            }


            let md_mk_name = JSONModelMktName {
                model_name: make_model.model_name.to_string(),
                marketing_name,
            };
            if !dev_makes_map.contains_key(make_model.brand_name.as_str()) {
                let mut model_market_names: Vec<JSONModelMktName> = Vec::new();
                model_market_names.push(md_mk_name);
                dev_makes_map.insert(make_model.brand_name, model_market_names);
            } else {
                let model_market_names_opt = dev_makes_map.get_mut(make_model.brand_name.as_str());
                let model_market_vec = model_market_names_opt.unwrap();
                model_market_vec.push(md_mk_name);
            }
        }
        let mut dev_makes_vec = lock_any(&self._device_makes);
        dev_makes_vec.clear();
        let keys = dev_makes_map.keys();
        for k in keys {
            dev_makes_vec.push(k.to_string());
        }
        dev_makes_vec.sort();
        for models in dev_makes_map.values_mut() {
            models.sort();
        }
        // fill the wm client field with the results of the previous process
        let mut dev_make_model_map = lock_any(&self._device_makes_map);
        dev_make_model_map.clear();
        dev_make_model_map.extend(dev_makes_map);
        return None;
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
