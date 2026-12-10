// Tests that need a server answer the real WM server cannot give on demand: error payloads, HTTP 500, a changed
// ltime between two calls, request counting. They use a small local HTTP stub (std only, no extra dependency).
// This module is compiled only for `cargo test` (see lib.rs). It can use private items of the crate.
//
use super::*;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};

pub struct StubReply {
    pub status: u16,
    pub body: String,
    pub delay_ms: u64,
}

impl StubReply {
    fn ok(body: String) -> StubReply {
        StubReply { status: 200, body, delay_ms: 0 }
    }
    fn status(status: u16, body: &str) -> StubReply {
        StubReply { status, body: body.to_string(), delay_ms: 0 }
    }
}

// receives the route (path from "/v2/") and the request body
type Handler = Box<dyn Fn(&str, &str) -> StubReply + Send + Sync>;

pub struct StubServer {
    port: u16,
    // (raw request path, request body) of every request received
    requests: Arc<Mutex<Vec<(String, String)>>>,
    stop: Arc<AtomicBool>,
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn handle_connection(mut stream: TcpStream, handler: &Handler, requests: &Mutex<Vec<(String, String)>>) {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        match find_header_end(&buf) {
            Some(pos) => {
                header_end = pos;
                break;
            }
            None => {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    return;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
        }
    }
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let path = head.lines().next().unwrap_or("").split(' ').nth(1).unwrap_or("").to_string();
    let mut content_length = 0usize;
    for line in head.lines().skip(1) {
        let lower = line.to_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            content_length = v.trim().parse().unwrap_or(0);
        }
    }
    let body_start = header_end + 4;
    while buf.len() < body_start + content_length {
        let n = stream.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body = String::from_utf8_lossy(&buf[body_start.min(buf.len())..]).to_string();
    requests.lock().unwrap().push((path.clone(), body.clone()));

    let route = match path.find("/v2/") {
        Some(i) => path[i..].to_string(),
        None => path.clone(),
    };
    let reply = handler(route.as_str(), body.as_str());
    if reply.delay_ms > 0 {
        std::thread::sleep(Duration::from_millis(reply.delay_ms));
    }
    let response = format!(
        "HTTP/1.1 {} STUB\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        reply.status, reply.body.len(), reply.body
    );
    let _ = stream.write_all(response.as_bytes());
}

impl StubServer {
    pub fn start(handler: Handler) -> StubServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let handler = Arc::new(handler);
        let (t_requests, t_stop) = (Arc::clone(&requests), Arc::clone(&stop));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if t_stop.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(stream) = stream {
                    let (h, r) = (Arc::clone(&handler), Arc::clone(&t_requests));
                    std::thread::spawn(move || handle_connection(stream, &h, &r));
                }
            }
        });
        StubServer { port, requests, stop }
    }

    pub fn client(&self) -> WmClient {
        self.client_with_base_uri("")
    }

    pub fn client_with_base_uri(&self, base_uri: &str) -> WmClient {
        WmClient::new("http", "127.0.0.1", self.port.to_string().as_str(), base_uri).unwrap()
    }

    pub fn port(&self) -> String {
        self.port.to_string()
    }

    // number of requests received for a route (for example "/v2/alldevices/json")
    pub fn count(&self, route: &str) -> usize {
        self.requests.lock().unwrap().iter().filter(|(p, _)| p.ends_with(route)).count()
    }

    pub fn paths(&self) -> Vec<String> {
        self.requests.lock().unwrap().iter().map(|(p, _)| p.clone()).collect()
    }

    pub fn last_body(&self, route: &str) -> String {
        let reqs = self.requests.lock().unwrap();
        reqs.iter().rev().find(|(p, _)| p.ends_with(route)).map(|(_, b)| b.clone()).unwrap_or_default()
    }
}

impl Drop for StubServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // wake up the accept loop so that the thread ends
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

fn info_body(ltime: &str) -> String {
    format!(r#"{{"wurfl_api_version":"1.0","wm_version":"stub","wurfl_info":"stub","important_headers":["User-Agent","Sec-CH-UA","Sec-CH-UA-Arch"],"static_caps":["brand_name","model_name"],"virtual_caps":["is_app"],"ltime":"{}"}}"#, ltime)
}

fn device_body(ltime: &str) -> String {
    format!(r#"{{"capabilities":{{"wurfl_id":"stub_device","brand_name":"StubBrand"}},"mtime":1,"ltime":"{}"}}"#, ltime)
}

// Answers like a healthy server. Tests wrap it to change one answer.
fn base_reply(route: &str, ltime: &str) -> StubReply {
    match route {
        "/v2/getinfo/json" => StubReply::ok(info_body(ltime)),
        "/v2/lookupuseragent/json" | "/v2/lookuprequest/json" | "/v2/lookupdeviceid/json" => StubReply::ok(device_body(ltime)),
        _ => StubReply::status(404, "not found"),
    }
}

fn healthy_server() -> StubServer {
    StubServer::start(Box::new(|route, _| base_reply(route, "L1")))
}

fn headers_ab(a: &str, b: &str) -> HashMap<String, String> {
    let mut h = HashMap::new();
    h.insert("Sec-CH-UA".to_string(), a.to_string());
    h.insert("Sec-CH-UA-Arch".to_string(), b.to_string());
    h
}

const ERR_UNKNOWN_ID: &str = "Error getting device using WURFL device ID specified device is missing";

// --- lookup_device_id: server error payloads ----------------------------------------------------------------

fn error_payload_server() -> StubServer {
    StubServer::start(Box::new(|route, _| match route {
        "/v2/lookupdeviceid/json" => StubReply::ok(format!(r#"{{"capabilities":null,"error":"{}","ltime":""}}"#, ERR_UNKNOWN_ID)),
        _ => base_reply(route, "L1"),
    }))
}

#[test]
fn lookup_device_id_with_server_error_returns_err_and_caches_nothing() {
    let server = error_payload_server();
    let mut client = server.client();
    client.set_cache_size(100);
    assert!(client.lookup_device_id("nope".to_string()).is_err());
    assert!(client.lookup_device_id("".to_string()).is_err());
    assert_eq!((0, 0), client.get_actual_cache_sizes());
}

#[test]
fn lookup_device_id_error_carries_server_message() {
    let server = error_payload_server();
    let client = server.client();
    let err = client.lookup_device_id("nope".to_string()).err().unwrap();
    assert!(err.msg.contains("device is missing"), "message was: {}", err.msg);
}

// capabilities present and error not empty: the client must return Err and must not cache the answer
fn error_field_server() -> StubServer {
    StubServer::start(Box::new(|route, _| match route {
        "/v2/lookupuseragent/json" | "/v2/lookuprequest/json" | "/v2/lookupdeviceid/json" =>
            StubReply::ok(r#"{"capabilities":{},"error":"Request body is empty","ltime":""}"#.to_string()),
        _ => base_reply(route, "L1"),
    }))
}

#[test]
fn lookup_with_error_field_returns_err_and_caches_nothing() {
    let server = error_field_server();
    let mut client = server.client();
    client.set_cache_size(100);
    assert!(client.lookup_useragent("ua".to_string()).is_err());
    assert!(client.lookup_device_id("id".to_string()).is_err());
    let mut h = HashMap::new();
    h.insert("User-Agent".to_string(), "ua".to_string());
    assert!(client.lookup_headers(h).is_err());
    assert_eq!((0, 0), client.get_actual_cache_sizes());
}

#[test]
fn lookup_with_http_500_returns_err_and_caches_nothing() {
    let server = StubServer::start(Box::new(|route, _| match route {
        "/v2/lookupuseragent/json" | "/v2/lookuprequest/json" | "/v2/lookupdeviceid/json" => StubReply::status(500, ""),
        _ => base_reply(route, "L1"),
    }));
    let mut client = server.client();
    client.set_cache_size(100);
    assert!(client.lookup_useragent("ua".to_string()).is_err());
    assert!(client.lookup_device_id("id".to_string()).is_err());
    assert_eq!((0, 0), client.get_actual_cache_sizes());
}

// --- cache behaviour of the lookups ---------------------------------------------------------------------------

#[test]
fn lookup_useragent_cache_hit_gives_same_device_without_server_call() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_cache_size(100);
    let first = client.lookup_useragent("ua-1".to_string()).unwrap();
    let second = client.lookup_useragent("ua-1".to_string()).unwrap();
    assert_eq!(first.capabilities, second.capabilities);
    assert_eq!(first.ltime, second.ltime);
    assert_eq!(1, server.count("/v2/lookupuseragent/json"));
}

#[test]
fn lookup_headers_cache_hit_gives_same_device_without_server_call() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_cache_size(100);
    let first = client.lookup_headers(headers_ab("x", "y")).unwrap();
    let second = client.lookup_headers(headers_ab("x", "y")).unwrap();
    assert_eq!(first.capabilities, second.capabilities);
    assert_eq!(1, server.count("/v2/lookuprequest/json"));
}

#[test]
fn lookup_headers_different_values_are_not_a_cache_hit() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_cache_size(100);
    client.lookup_headers(headers_ab("x", "y")).unwrap();
    client.lookup_headers(headers_ab("x", "z")).unwrap();
    assert_eq!(2, server.count("/v2/lookuprequest/json"));
}

#[test]
fn lookup_headers_values_split_differently_are_not_a_cache_hit() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_cache_size(100);
    client.lookup_headers(headers_ab("ab", "c")).unwrap();
    client.lookup_headers(headers_ab("a", "bc")).unwrap();
    assert_eq!(2, server.count("/v2/lookuprequest/json"));
}

// --- the private cache key function ---------------------------------------------------------------------------

#[test]
fn cache_key_same_input_same_key_different_input_different_key() {
    let server = healthy_server();
    let client = server.client();
    let k1 = client._get_user_agent_cache_key(&headers_ab("x", "y"));
    let k2 = client._get_user_agent_cache_key(&headers_ab("x", "y"));
    let k3 = client._get_user_agent_cache_key(&headers_ab("x", "z"));
    assert_eq!(k1, k2);
    assert_ne!(k1, k3);
}

#[test]
fn cache_key_values_split_differently_give_different_keys() {
    let server = healthy_server();
    let client = server.client();
    let k1 = client._get_user_agent_cache_key(&headers_ab("ab", "c"));
    let k2 = client._get_user_agent_cache_key(&headers_ab("a", "bc"));
    assert_ne!(k1, k2);
}

// --- lookup_headers with bytes that are not UTF-8 -------------------------------------------------------------

#[test]
fn lookup_headers_with_non_utf8_value_does_not_panic() {
    let server = healthy_server();
    let client = server.client();
    let headers: Vec<(&str, Vec<u8>)> = vec![("User-Agent", vec![0xff, 0xfe, b'a'])];
    // either Ok (lossy conversion) or Err is accepted, a panic is not
    let _ = client.lookup_headers(headers);
}

// --- ltime: cache invalidation --------------------------------------------------------------------------------

#[test]
fn get_info_clears_caches_when_server_ltime_changes() {
    let ltime = Arc::new(Mutex::new("L1".to_string()));
    let h_ltime = Arc::clone(&ltime);
    let server = StubServer::start(Box::new(move |route, _| base_reply(route, h_ltime.lock().unwrap().as_str())));
    let mut client = server.client();
    client.set_cache_size(100);
    client.lookup_useragent("ua-1".to_string()).unwrap();
    assert_eq!((0, 1), client.get_actual_cache_sizes());

    *ltime.lock().unwrap() = "L2".to_string();
    client.get_info().unwrap();
    assert_eq!((0, 0), client.get_actual_cache_sizes());
}

// --- caches: size, clear --------------------------------------------------------------------------------------

#[test]
fn set_cache_size_zero_does_not_panic_and_stores_no_user_agent() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_cache_size(0);
    assert!(client.lookup_useragent("ua-1".to_string()).is_ok());
    assert!(client.lookup_useragent("ua-2".to_string()).is_ok());
    // the size only applies to the user-agent cache: the device-id cache has a fixed size
    assert!(client.lookup_device_id("id-1".to_string()).is_ok());
    assert_eq!((1, 0), client.get_actual_cache_sizes());
}

#[test]
fn set_cache_size_purges_existing_entries() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_cache_size(100);
    client.lookup_useragent("ua-1".to_string()).unwrap();
    assert_eq!((0, 1), client.get_actual_cache_sizes());
    client.set_cache_size(100);
    assert_eq!((0, 0), client.get_actual_cache_sizes());
}

fn enumeration_server() -> StubServer {
    StubServer::start(Box::new(|route, _| match route {
        "/v2/alldeviceosversions/json" => StubReply::ok(r#"[{"device_os":"iOS","device_os_version":"10"},{"device_os":"Android","device_os_version":"9"}]"#.to_string()),
        "/v2/alldevices/json" => StubReply::ok(r#"[{"brand_name":"B","model_name":"m1","marketing_name":"M1"},{"brand_name":"A","model_name":"m2"}]"#.to_string()),
        _ => base_reply(route, "L1"),
    }))
}

#[test]
fn clear_caches_removes_lookup_cache_and_enumeration_data() {
    let server = enumeration_server();
    let mut client = server.client();
    client.set_cache_size(100);
    client.lookup_useragent("ua-1".to_string()).unwrap();
    client.lookup_device_id("id-1".to_string()).unwrap();
    assert_eq!(2, client.get_all_oses().unwrap().len());
    assert_eq!(1, server.count("/v2/alldeviceosversions/json"));
    assert_eq!((1, 1), client.get_actual_cache_sizes());

    client.clear_caches();
    assert_eq!((0, 0), client.get_actual_cache_sizes());
    // the enumeration data is downloaded again
    assert_eq!(2, client.get_all_oses().unwrap().len());
    assert_eq!(2, server.count("/v2/alldeviceosversions/json"));
}

// --- enumerations ---------------------------------------------------------------------------------------------

#[test]
fn enumerations_return_the_server_data() {
    let server = enumeration_server();
    let client = server.client();
    let mut oses = client.get_all_oses().unwrap();
    oses.sort();
    assert_eq!(vec!["Android".to_string(), "iOS".to_string()], oses);
    assert_eq!(vec!["10".to_string()], client.get_all_versions_for_os("iOS").unwrap());
    let mut makes = client.get_all_device_makes().unwrap();
    makes.sort();
    assert_eq!(vec!["A".to_string(), "B".to_string()], makes);
    let devices = client.get_all_devices_for_make("A".to_string()).unwrap();
    assert_eq!(1, devices.len());
    assert_eq!("", devices[0].marketing_name);
}

fn failing_enumeration_server(status: u16, body: &'static str) -> StubServer {
    StubServer::start(Box::new(move |route, _| match route {
        "/v2/alldeviceosversions/json" | "/v2/alldevices/json" => StubReply::status(status, body),
        _ => base_reply(route, "L1"),
    }))
}

#[test]
fn enumerations_with_http_500_return_err() {
    let server = failing_enumeration_server(500, "");
    let client = server.client();
    assert!(client.get_all_versions_for_os("iOS").is_err());
    assert!(client.get_all_device_makes().is_err());
    assert!(client.get_all_devices_for_make("A".to_string()).is_err());
}

#[test]
fn get_all_oses_with_http_500_returns_err() {
    let server = failing_enumeration_server(500, "");
    let client = server.client();
    assert!(client.get_all_oses().is_err());
}

#[test]
fn enumerations_error_mentions_http_status() {
    let server = failing_enumeration_server(500, "");
    let client = server.client();
    let err = client.get_all_device_makes().err().unwrap();
    assert!(err.msg.contains("500"), "message was: {}", err.msg);
    let err = client.get_all_versions_for_os("iOS").err().unwrap();
    assert!(err.msg.contains("500"), "message was: {}", err.msg);
}

#[test]
fn get_all_oses_with_bad_body_returns_err() {
    let server = failing_enumeration_server(200, "this is not json");
    let client = server.client();
    assert!(client.get_all_oses().is_err());
}

#[test]
fn concurrent_first_enumeration_calls_download_once() {
    let server = StubServer::start(Box::new(|route, _| match route {
        // slow answer, so that all threads call before the first download ends
        "/v2/alldevices/json" => StubReply { status: 200, body: r#"[{"brand_name":"A","model_name":"m"}]"#.to_string(), delay_ms: 200 },
        _ => base_reply(route, "L1"),
    }));
    let client = Arc::new(server.client());
    let mut threads = vec![];
    for _ in 0..8 {
        let c = Arc::clone(&client);
        threads.push(std::thread::spawn(move || c.get_all_device_makes().unwrap().len()));
    }
    for t in threads {
        assert_eq!(1, t.join().unwrap());
    }
    assert_eq!(1, server.count("/v2/alldevices/json"));
}

#[test]
fn enumerations_are_sorted() {
    let makes: Vec<String> = (0..30).rev().map(|i| format!(r#"{{"brand_name":"brand{:02}","model_name":"m"}}"#, i)).collect();
    let body = format!("[{}]", makes.join(","));
    let server = StubServer::start(Box::new(move |route, _| match route {
        "/v2/alldevices/json" => StubReply::ok(body.clone()),
        _ => base_reply(route, "L1"),
    }));
    let client = server.client();
    let result = client.get_all_device_makes().unwrap();
    let mut sorted = result.clone();
    sorted.sort();
    assert_eq!(sorted, result);
}

// --- requested capabilities: behaviour with names the server does not know -----------------------------------
// These tests record the current behaviour. It must not change.

fn requested(server: &StubServer) -> (serde_json::Value, serde_json::Value) {
    let body: serde_json::Value = serde_json::from_str(server.last_body("/v2/lookupuseragent/json").as_str()).unwrap();
    (body["requested_caps"].clone(), body["requested_vcaps"].clone())
}

#[test]
fn set_requested_static_capabilities_with_only_unknown_names_keeps_previous_list() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_requested_static_capabilities(Some(vec!["brand_name"]));
    client.set_requested_static_capabilities(Some(vec!["bogus_cap"]));
    client.lookup_useragent("ua".to_string()).unwrap();
    assert_eq!(serde_json::json!(["brand_name"]), requested(&server).0);
}

#[test]
fn set_requested_capabilities_splits_static_virtual_and_drops_unknown_names() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_requested_capabilities(Some(vec!["brand_name", "is_app", "bogus_cap"]));
    client.lookup_useragent("ua".to_string()).unwrap();
    let (caps, vcaps) = requested(&server);
    assert_eq!(serde_json::json!(["brand_name"]), caps);
    assert_eq!(serde_json::json!(["is_app"]), vcaps);
}

#[test]
fn set_requested_capabilities_with_only_unknown_names_sends_empty_lists() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_requested_capabilities(Some(vec!["bogus_cap"]));
    client.lookup_useragent("ua".to_string()).unwrap();
    let (caps, vcaps) = requested(&server);
    assert_eq!(serde_json::json!([]), caps);
    assert_eq!(serde_json::json!([]), vcaps);
}

#[test]
fn set_requested_capabilities_none_sends_null_lists() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_requested_capabilities(None);
    client.lookup_useragent("ua".to_string()).unwrap();
    let (caps, vcaps) = requested(&server);
    assert!(caps.is_null());
    assert!(vcaps.is_null());
}

// --- WmClient::new: scheme and base_uri -----------------------------------------------------------------------

#[test]
fn new_with_unsupported_scheme_returns_err() {
    let server = healthy_server();
    let res = WmClient::new("ftp", "127.0.0.1", server.port().as_str(), "");
    assert!(res.is_err());
    assert!(res.err().unwrap().msg.starts_with("Unable to create WURFL Microservice client"));
}

#[test]
fn new_with_server_down_error_keeps_message_prefix() {
    let res = WmClient::new("http", "127.0.0.1", "1", "");
    assert!(res.is_err());
    assert!(res.err().unwrap().msg.starts_with("Unable to create WURFL Microservice client"));
}

#[test]
fn base_uri_empty_gives_plain_path() {
    let server = healthy_server();
    let _ = server.client_with_base_uri("");
    assert_eq!(vec!["/v2/getinfo/json".to_string()], server.paths());
}

#[test]
fn base_uri_without_slashes_is_put_between_host_and_path() {
    let server = healthy_server();
    let _ = server.client_with_base_uri("wm");
    assert_eq!(vec!["/wm/v2/getinfo/json".to_string()], server.paths());
}

#[test]
fn base_uri_with_slashes_is_trimmed() {
    let server = healthy_server();
    let _ = server.client_with_base_uri("/wm/");
    assert_eq!(vec!["/wm/v2/getinfo/json".to_string()], server.paths());
    let server2 = healthy_server();
    let _ = server2.client_with_base_uri("/");
    assert_eq!(vec!["/v2/getinfo/json".to_string()], server2.paths());
}

// --- cache key type -------------------------------------------------------------------------------------------

#[test]
fn cache_type_default_is_plain() {
    let server = healthy_server();
    let client = server.client();
    assert_eq!(CacheKeyType::Plain, client.get_cache_type());
}

#[test]
fn get_cache_type_returns_the_value_set() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_cache_type(CacheKeyType::Md5Hashed);
    assert_eq!(CacheKeyType::Md5Hashed, client.get_cache_type());
    client.set_cache_type(CacheKeyType::Plain);
    assert_eq!(CacheKeyType::Plain, client.get_cache_type());
}

#[test]
fn cache_key_plain_holds_the_header_values() {
    let server = healthy_server();
    let client = server.client();
    let key = client._get_user_agent_cache_key(&headers_ab("x", "y"));
    // important headers of the stub: User-Agent, Sec-CH-UA, Sec-CH-UA-Arch
    assert_eq!("\0x\0y\0", key);
}

#[test]
fn cache_key_md5_hashed_is_hex_digest_of_the_plain_key() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_cache_type(CacheKeyType::Md5Hashed);
    let key = client._get_user_agent_cache_key(&headers_ab("x", "y"));
    assert_eq!(32, key.len());
    assert!(key.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    assert_eq!(format!("{:x}", md5::compute("\0x\0y\0")), key);
    let k_ab = client._get_user_agent_cache_key(&headers_ab("ab", "c"));
    let k_a = client._get_user_agent_cache_key(&headers_ab("a", "bc"));
    assert_ne!(k_ab, k_a);
}

#[test]
fn set_cache_type_clears_caches() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_cache_size(100);
    client.lookup_useragent("ua-1".to_string()).unwrap();
    client.lookup_device_id("id-1".to_string()).unwrap();
    assert_eq!((1, 1), client.get_actual_cache_sizes());
    client.set_cache_type(CacheKeyType::Md5Hashed);
    assert_eq!((0, 0), client.get_actual_cache_sizes());
}

#[test]
fn set_cache_size_keeps_cache_type() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_cache_type(CacheKeyType::Md5Hashed);
    client.set_cache_size(100);
    assert_eq!(CacheKeyType::Md5Hashed, client.get_cache_type());
}

#[test]
fn both_cache_types_give_hits_and_same_device() {
    for key_type in [CacheKeyType::Plain, CacheKeyType::Md5Hashed] {
        let server = healthy_server();
        let mut client = server.client();
        client.set_cache_type(key_type);
        client.set_cache_size(100);
        let d1 = client.lookup_headers(headers_ab("x", "y")).unwrap();
        let d2 = client.lookup_headers(headers_ab("x", "y")).unwrap();
        let d3 = client.lookup_useragent("ua".to_string()).unwrap();
        let d4 = client.lookup_useragent("ua".to_string()).unwrap();
        assert_eq!(d1.capabilities, d2.capabilities);
        assert_eq!(d3.capabilities, d4.capabilities);
        assert_eq!(1, server.count("/v2/lookuprequest/json"), "{:?}", key_type);
        assert_eq!(1, server.count("/v2/lookupuseragent/json"), "{:?}", key_type);
    }
}

// lookup_useragent and lookup_headers with only the user-agent share the cache entry
#[test]
fn lookup_useragent_and_lookup_headers_share_the_cache_entry() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_cache_size(100);
    client.lookup_useragent("ua".to_string()).unwrap();
    let mut h = HashMap::new();
    h.insert("user-agent".to_string(), "ua".to_string());
    client.lookup_headers(h).unwrap();
    assert_eq!(0, server.count("/v2/lookuprequest/json"));
    assert_eq!((0, 1), client.get_actual_cache_sizes());
}

// --- lookup_headers: header name matching -----------------------------------------------------------------

#[test]
fn lookup_headers_sends_only_important_headers_with_server_casing() {
    let server = healthy_server();
    let client = server.client();
    let mut h = HashMap::new();
    h.insert("user-agent".to_string(), "ua".to_string());
    h.insert("SEC-CH-UA".to_string(), "brand".to_string());
    h.insert("Sec-CH-UA-Arch".to_string(), "".to_string()); // empty: not sent
    h.insert("X-Other".to_string(), "other".to_string()); // not an important header: not sent
    client.lookup_headers(h).unwrap();
    let body: serde_json::Value = serde_json::from_str(server.last_body("/v2/lookuprequest/json").as_str()).unwrap();
    assert_eq!(serde_json::json!({"User-Agent": "ua", "Sec-CH-UA": "brand"}), body["lookup_headers"]);
}

// --- shared lookups -------------------------------------------------------------------------------------------

#[test]
fn shared_lookups_return_the_cached_device_without_copy() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_cache_size(100);
    let a = client.lookup_useragent_shared("ua".to_string()).unwrap();
    let b = client.lookup_useragent_shared("ua".to_string()).unwrap();
    assert!(Arc::ptr_eq(&a, &b));
    let c = client.lookup_headers_shared(headers_ab("x", "y")).unwrap();
    let d = client.lookup_headers_shared(headers_ab("x", "y")).unwrap();
    assert!(Arc::ptr_eq(&c, &d));
    let e = client.lookup_device_id_shared("id".to_string()).unwrap();
    let f = client.lookup_device_id_shared("id".to_string()).unwrap();
    assert!(Arc::ptr_eq(&e, &f));
    assert_eq!("StubBrand", a.capabilities.get("brand_name").unwrap());
}

#[test]
fn shared_and_copy_lookups_return_the_same_data() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_cache_size(100);
    let copy = client.lookup_useragent("ua".to_string()).unwrap();
    let shared = client.lookup_useragent_shared("ua".to_string()).unwrap();
    assert_eq!(copy.capabilities, shared.capabilities);
    assert_eq!(1, server.count("/v2/lookupuseragent/json"));
}

#[test]
fn shared_lookup_with_server_error_returns_err() {
    let server = error_field_server();
    let mut client = server.client();
    client.set_cache_size(100);
    assert!(client.lookup_useragent_shared("ua".to_string()).is_err());
    assert!(client.lookup_device_id_shared("id".to_string()).is_err());
    assert_eq!((0, 0), client.get_actual_cache_sizes());
}

// --- cache statistics -----------------------------------------------------------------------------------------

#[test]
fn cache_stats_count_hits_and_misses() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_cache_size(100);
    client.lookup_useragent("ua-1".to_string()).unwrap();
    client.lookup_useragent("ua-1".to_string()).unwrap();
    client.lookup_headers(headers_ab("x", "y")).unwrap();
    client.lookup_device_id("id-1".to_string()).unwrap();
    client.lookup_device_id_shared("id-1".to_string()).unwrap();
    client.lookup_device_id("id-1".to_string()).unwrap();
    let stats = client.get_cache_stats();
    assert_eq!((1, 2), (stats.ua_hits, stats.ua_misses));
    assert_eq!((2, 1), (stats.device_id_hits, stats.device_id_misses));
}

#[test]
fn cache_stats_are_not_counted_without_cache() {
    let server = healthy_server();
    let client = server.client();
    client.lookup_useragent("ua-1".to_string()).unwrap();
    let stats = client.get_cache_stats();
    assert_eq!((0, 0, 0, 0), (stats.ua_hits, stats.ua_misses, stats.device_id_hits, stats.device_id_misses));
}

#[test]
fn reset_cache_stats_sets_counters_to_zero_and_keeps_cache() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_cache_size(100);
    client.lookup_useragent("ua-1".to_string()).unwrap();
    client.lookup_useragent("ua-1".to_string()).unwrap();
    let before = client.get_cache_stats().last_reset;
    client.reset_cache_stats();
    let stats = client.get_cache_stats();
    assert_eq!((0, 0), (stats.ua_hits, stats.ua_misses));
    assert!(stats.last_reset >= before);
    assert_eq!((0, 1), client.get_actual_cache_sizes());
}

// --- JSONInfoData::ltime --------------------------------------------------------------------------------------

#[test]
fn info_ltime_getter_returns_server_ltime() {
    let server = healthy_server();
    let client = server.client();
    assert_eq!("L1", client.get_info().unwrap().ltime());
}

// --- one client shared by several threads -----------------------------------------------------------------

#[test]
fn client_can_be_shared_between_threads_without_mutex() {
    let server = healthy_server();
    let mut client = server.client();
    client.set_cache_size(1000);
    let client = Arc::new(client);
    let mut threads = vec![];
    for t in 0..8 {
        let c = Arc::clone(&client);
        threads.push(std::thread::spawn(move || {
            for i in 0..20 {
                let ua = format!("ua-{}", (t + i) % 10);
                assert_eq!("StubBrand", c.lookup_useragent(ua).unwrap().capabilities.get("brand_name").unwrap());
                c.lookup_headers(headers_ab("x", "y")).unwrap();
                c.lookup_device_id("id".to_string()).unwrap();
            }
        }));
    }
    for t in threads {
        t.join().unwrap();
    }
    let (did, ua) = client.get_actual_cache_sizes();
    assert_eq!(1, did);
    assert_eq!(11, ua);
}

// --- WmClient::new error keeps the cause ----------------------------------------------------------------------

#[test]
fn new_error_message_keeps_the_cause() {
    let server = StubServer::start(Box::new(|route, _| match route {
        "/v2/getinfo/json" => StubReply::status(503, "maintenance"),
        _ => StubReply::status(404, ""),
    }));
    let msg = WmClient::new("http", "127.0.0.1", server.port().as_str(), "").err().unwrap().msg;
    assert!(msg.starts_with("Unable to create WURFL Microservice client: unable to get info from WM server"), "{}", msg);
    assert!(msg.contains("503"), "{}", msg);
}
