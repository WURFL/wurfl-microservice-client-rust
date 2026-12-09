//! Client for the WURFL Microservice server (by ScientiaMobile, Inc.): device detection from user-agent,
//! HTTP headers or WURFL device id, with an optional client-side cache.
mod cache;
mod model;
mod wmclient;

pub use crate::cache::Cache;
pub use crate::model::{CacheKeyType, CacheStats, JSONDeviceData, JSONInfoData, JSONModelMktName, WmError};
pub use crate::wmclient::{WmClient, DEVICE_ID_CACHE_TYPE, USERAGENT_CACHE_TYPE};
