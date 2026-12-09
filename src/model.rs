// Data types exchanged with the WURFL Microservice server, and the error type of the client.
use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Holds info about WURFL microservice running server
#[derive(Debug, Serialize, Deserialize)]
pub struct JSONInfoData {
    pub wurfl_api_version: String,
    pub wm_version: String,
    pub wurfl_info: String,
    pub important_headers: Vec<String>,
    pub static_caps: Vec<String>,
    pub virtual_caps: Vec<String>,
    #[serde(default)]
    pub(crate) ltime: String,
}

impl JSONInfoData {
    /// Load time of the WURFL file on the server. It changes when the server loads the WURFL file again.
    pub fn ltime(&self) -> &str {
        self.ltime.as_str()
    }
}

/// Holds the detected device data received from WURFL Microservice server.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct JSONDeviceData {
    // the server sends "capabilities": null together with an error message
    #[serde(default, deserialize_with = "null_as_empty_map")]
    pub capabilities: HashMap<String, String>,
    // WM server >= 2.18.0 omits "error" on success, so it must default to an empty string
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub mtime: i64,
    #[serde(default)]
    pub ltime: String,
}

fn null_as_empty_map<'de, D>(deserializer: D) -> Result<HashMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt: Option<HashMap<String, String>> = Option::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

/// How the client builds the key of its user-agent (headers) cache. See `WmClient::set_cache_type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CacheKeyType {
    /// The key is the text of the header values. Fastest lookups; each cache entry holds the full header text,
    /// so the cache uses more memory when many or long headers are used.
    #[default]
    Plain,
    /// The key is the MD5 digest (32 hex characters) of the header values. Each key has a fixed size, so the cache
    /// uses less memory with long headers; each lookup costs the MD5 computation.
    Md5Hashed,
}

/// Cache hit and miss counters of a client. See `WmClient::get_cache_stats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheStats {
    /// Lookups by user-agent or headers answered from the cache
    pub ua_hits: u64,
    /// Lookups by user-agent or headers sent to the server
    pub ua_misses: u64,
    /// Lookups by device id answered from the cache
    pub device_id_hits: u64,
    /// Lookups by device id sent to the server
    pub device_id_misses: u64,
    /// Time of the last `reset_cache_stats`, or of the client creation
    pub last_reset: std::time::SystemTime,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct JSONMakeModel {
    pub(crate) brand_name: String,
    pub(crate) model_name: String,
    pub(crate) marketing_name: Option<String>
}

#[derive(Debug, Serialize, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
pub struct  JSONModelMktName {
    pub model_name: String,
    pub marketing_name: String
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct JSONDeviceOsVersions {
    pub(crate) device_os: String,
    pub(crate) device_os_version: String,
}

/// Request - data object that is sent to the WM server in POST requests
#[derive(Debug, Serialize)]
pub(crate) struct Request {
    lookup_headers: Option<HashMap<String, String>>,
    requested_caps: Option<Vec<String>>,
    requested_vcaps: Option<Vec<String>>,
    wurfl_id: Option<String>,
}

impl Request {
    pub(crate) fn new(lh: Option<HashMap<String, String>>, req_caps: Option<Vec<String>>, req_vcaps: Option<Vec<String>>, wid: Option<String>) -> Request {
        Request {
            lookup_headers: lh,
            requested_caps: req_caps,
            requested_vcaps: req_vcaps,
            wurfl_id: wid
        }
    }
}

// Custom error for WURFL handle operations
#[derive(Error, Debug)]
pub struct WmError {
    pub msg: String,
}

impl std::fmt::Display for WmError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.msg)
    }
}

impl From<reqwest::Error> for WmError {
    fn from(reqw_err: reqwest::Error) -> Self {
        WmError{msg: reqw_err.to_string()}
    }
}