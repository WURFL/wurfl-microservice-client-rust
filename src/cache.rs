// LRU caches of the client: devices by user-agent (headers) and by device id.
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, MutexGuard};

use lru::LruCache;

use crate::model::JSONDeviceData;
use crate::wmclient::{DEVICE_ID_CACHE_TYPE, USERAGENT_CACHE_TYPE};

// None: a cache of size 0, it stores nothing
type DeviceLru = Mutex<Option<LruCache<String, Arc<JSONDeviceData>>>>;

/// Two LRU caches: one for user-agent (headers) lookups and one for device-id lookups.
/// Devices are stored as `Arc<JSONDeviceData>`, so a cache hit does not copy the capabilities.
pub struct Cache {
    _ua_cache: Arc<DeviceLru>,
    _dev_id_cache: Arc<DeviceLru>,
}

const DEVICE_ID_CACHE_SIZE: usize = 20000;

// A thread that panics while it holds a cache lock poisons the lock. The cache holds no data that a panic can
// leave half written (an LRU entry is put or not), so the other threads go on using it.
fn lock(cache: &DeviceLru) -> MutexGuard<'_, Option<LruCache<String, Arc<JSONDeviceData>>>> {
    cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Cache {
    pub fn new(max_size: usize) -> Cache {
        Cache {
            _ua_cache: Arc::new(Mutex::new(NonZeroUsize::new(max_size).map(LruCache::new))),
            _dev_id_cache: Arc::new(Mutex::new(NonZeroUsize::new(DEVICE_ID_CACHE_SIZE).map(LruCache::new))),
        }
    }

    pub fn clear(&self) {
        lock(&self._ua_cache).iter_mut().for_each(|c| c.clear());
        lock(&self._dev_id_cache).iter_mut().for_each(|c| c.clear());
    }

    /// Returns the number of entries in the (device-id cache, user-agent cache).
    pub fn get_actual_sizes(&self) -> (usize, usize) {
        let did_size = lock(&self._dev_id_cache).as_ref().map_or(0, |c| c.len());
        let ua_size = lock(&self._ua_cache).as_ref().map_or(0, |c| c.len());
        (did_size, ua_size)
    }

    pub fn put(&self, cache_type: String, key: String, value: JSONDeviceData) {
        self.put_shared(cache_type.as_str(), key, Arc::new(value));
    }

    /// Returns a copy of the cached device.
    pub fn get(&self, cache_type: String, key: String) -> Option<JSONDeviceData> {
        self.get_shared(cache_type.as_str(), key.as_str()).map(|d| (*d).clone())
    }

    fn select(&self, cache_type: &str) -> Option<&DeviceLru> {
        if cache_type == USERAGENT_CACHE_TYPE {
            Some(&self._ua_cache)
        } else if cache_type == DEVICE_ID_CACHE_TYPE {
            Some(&self._dev_id_cache)
        } else {
            None
        }
    }

    pub(crate) fn put_shared(&self, cache_type: &str, key: String, value: Arc<JSONDeviceData>) {
        if let Some(cache) = self.select(cache_type) {
            if let Some(lru) = lock(cache).as_mut() {
                lru.put(key, value);
            }
        }
    }

    pub(crate) fn get_shared(&self, cache_type: &str, key: &str) -> Option<Arc<JSONDeviceData>> {
        let cache = self.select(cache_type)?;
        let mut guard = lock(cache);
        guard.as_mut()?.get(key).cloned()
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    // A thread that panics while it holds a cache lock poisons the lock. The other threads must be able to go on
    // using the cache.
    #[test]
    fn cache_is_usable_after_a_thread_panicked_while_holding_the_lock() {
        let cache = Arc::new(Cache::new(10));
        let c = Arc::clone(&cache);
        let _ = std::thread::spawn(move || {
            let _guard = c._ua_cache.lock().unwrap();
            panic!("panic while holding the cache lock");
        }).join();

        let device = JSONDeviceData { capabilities: HashMap::new(), error: String::new(), mtime: 1, ltime: "1".to_string() };
        cache.put(USERAGENT_CACHE_TYPE.to_string(), "key".to_string(), device);
        assert!(cache.get(USERAGENT_CACHE_TYPE.to_string(), "key".to_string()).is_some());
        assert_eq!((0, 1), cache.get_actual_sizes());
    }
}
