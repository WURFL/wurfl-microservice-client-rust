### 0.3.1
Fixes for one client shared by many threads (`Arc<WmClient>`) when the server loads a new WURFL file. No API change.
- A lookup could put a device detected with the old WURFL file into the cache after the clear. Cache hits then returned the old data until the entry left the cache. A reply made with the old file could also set the client ltime back
- `get_all_versions_for_os` and `get_all_devices_for_make` could fail for every name until the next server reload: a clear could empty the version or model data but not the list
- `get_all_oses` and `get_all_device_makes` could return an empty list as success when a clear came during the call
- A download of enumeration data that started before a server reload could be stored after the clear
- Regression tests for these cases (local stub server). `RACE_SECS` and `RACE_BURN` make longer runs

### 0.3.0
No breaking changes: existing code compiles and works as before.

Fixes
- A server error response (`"capabilities": null` with an error message) is now returned as `WmError` with the server message, instead of a generic JSON decoding error
- The `error` field and the HTTP status of lookup responses are now checked; error responses are never cached
- `get_info` now clears the caches when the server has loaded a new WURFL file
- Enumeration methods now return `WmError` (with the HTTP status) when the download fails or the data cannot be parsed. Before, `get_all_oses` returned an empty list as success
- `lookup_headers` no longer panics when a header value is not valid UTF-8 (lossy conversion)
- The cache can be used after a thread panicked while holding a cache lock (poisoned lock)
- Cache keys put a separator between header values: before, `("ab", "c")` and `("a", "bc")` used the same cache entry
- The MD5 cache key is now the hex digest; before, it was a lossy UTF-8 conversion of the raw digest bytes
- `base_uri` is trimmed: `"/"`, `"wm"`, `"/wm/"` give the expected URLs (before, `"/"` made every lookup fail)
- `WmClient::new` rejects schemes other than http and https, and its error message now includes the cause
- Concurrent first calls of the enumeration methods download the data once

New
- `set_cache_type(CacheKeyType)` / `get_cache_type()`: `Plain` (default, header text as key: faster, more memory) or `Md5Hashed` (MD5 hex digest: less memory, slower)
- `lookup_useragent_shared`, `lookup_headers_shared`, `lookup_device_id_shared`: return `Arc<JSONDeviceData>` without copying the cached device
- `get_cache_stats()` / `reset_cache_stats()` and `CacheStats`: cache hit and miss counters
- `JSONInfoData::ltime()`: load time of the WURFL file on the server

Changes
- Lookup methods take `&self`: one client can be shared as `Arc<WmClient>` by many threads without a `Mutex`. Code that passes `&mut` still compiles (an unused `mut` gives a warning)
- Faster cache hits: the default cache key is no longer an MD5 digest, the key is built without copying the headers, the headers are matched without building a lower-case copy, and the request is built only on a cache miss. Measured hit time with 5 capabilities, one thread: user-agent from 1.3 µs to about 0.5 µs, all headers from 6.3 µs to about 2 µs. With `Plain` keys the cache uses more memory (about 450 bytes more per entry with all headers)
- Enumeration results are sorted
- `hyper` and `tokio` moved to `[dev-dependencies]` (used only by the example); `lru` updated to 0.19, `thiserror` to 2.0
- `include!` replaced by modules; all public names stay at the crate root
- Removed the `Drop` implementation of `WmClient` (it only cleared caches that are freed anyway)
- Unit tests with a local stub server (error responses, HTTP errors, cache key, statistics, threads); no WURFL Microservice server needed for them
- README: Rust version, blocking client, thread sharing, cache options, timeout unit (milliseconds), tests

### 0.2.1
- Fixed device lookups failing to deserialize when the server omits the `error` field on success (WM server >= 2.18.0). `error`, `mtime` and `ltime` now default when absent
- Fixed `lookup_headers` never clearing the caches when the server reloads its WURFL file (it compared the client's own ltime with itself instead of the one received from the server)
- Fixed `get_all_*` enumeration requests sending the client name in a second `Content-Type` header instead of `User-Agent`
- `get_api_version()` now returns "0.2.1" (the version is a fixed string in the code)
- Added tests (live server) for cache invalidation when the server ltime changes

### 0.2.0
- Updated rust edition used and project dependencies

### 0.1.1
- Added changelog. Small documentation changes

### 0.1.0
- Initial version: GetInfo, LookupUseragent, LookupRequest, LookupDeviceId and other functions to set cache and requested capabilitities