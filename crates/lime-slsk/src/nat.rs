//! Minimal UPnP Internet Gateway Device client: SSDP discovery and SOAP
//! `AddPortMapping` / `DeletePortMapping` / `GetExternalIPAddress`.
//!
//! Written from the UPnP IGD:1 / WANIPConnection:1 specifications. No
//! third-party dependencies; plain HTTP/1.1 over `TcpStream`.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

const SSDP_ADDR: &str = "239.255.255.250:1900";
/// Largest device description we read.
const MAX_DESCRIPTION: usize = 256 * 1024;
/// Largest SOAP answer we read.
const MAX_SOAP_RESPONSE: usize = 64 * 1024;

const SEARCH_TARGETS: &[&str] = &[
    "urn:schemas-upnp-org:device:InternetGatewayDevice:1",
    "urn:schemas-upnp-org:service:WANIPConnection:1",
    "urn:schemas-upnp-org:service:WANPPPConnection:1",
];

/// A discovered gateway's WAN connection service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gateway {
    /// Absolute control URL (`http://host:port/path`).
    pub control_url: String,
    pub service_type: String,
    /// Our LAN address as seen on the route to the gateway.
    pub local_ip: Ipv4Addr,
}

fn other(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

/// Discover an IGD on the LAN.
pub fn discover(timeout: Duration) -> io::Result<Gateway> {
    let sock = UdpSocket::bind("0.0.0.0:0")?;
    sock.set_read_timeout(Some(Duration::from_millis(300)))?;
    for st in SEARCH_TARGETS {
        let req = format!(
            "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {st}\r\n\r\n"
        );
        sock.send_to(req.as_bytes(), SSDP_ADDR)?;
    }
    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 2048];
    let mut tried = Vec::new();
    while Instant::now() < deadline {
        let (n, from) = match sock.recv_from(&mut buf) {
            Ok(r) => r,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(e) => return Err(e),
        };
        let text = String::from_utf8_lossy(&buf[..n]);
        let Some(loc) = parse_ssdp_location(&text) else {
            continue;
        };
        // Only the responder itself, and only on the LAN (no SSRF via a
        // spoofed LOCATION pointing elsewhere).
        if !location_allowed(&loc, from.ip()) || tried.contains(&loc) {
            continue;
        }
        tried.push(loc.clone());
        if let Ok(gw) = gateway_from_location(&loc) {
            return Ok(gw);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "no UPnP gateway found",
    ))
}

/// A private (RFC 1918) or link-local IPv4 address: where a home gateway
/// lives. Loopback is allowed for tests.
fn lan_address(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local() || ip.is_loopback()
}

/// The SSDP `LOCATION` must be `http://<responder IPv4>:port/...` with the
/// responder on the LAN.
pub(crate) fn location_allowed(location: &str, responder: IpAddr) -> bool {
    let IpAddr::V4(responder) = responder.to_canonical() else {
        return false;
    };
    match parse_url(location) {
        Some((host, _, _)) => {
            host.parse::<Ipv4Addr>().is_ok_and(|h| h == responder) && lan_address(responder)
        }
        None => false,
    }
}

/// A service type we are willing to echo into SOAP headers and XML.
pub(crate) fn service_type_ok(st: &str) -> bool {
    !st.is_empty()
        && st.len() <= 256
        && !st.contains(['"', '\'', '\r', '\n', '<', '>', '&'])
        && !st.chars().any(char::is_control)
}

/// Build the gateway from a device description fetched from `location`.
/// The control URL must point at the same host as `location`.
pub(crate) fn gateway_from_description(location: &str, xml: &str, local: SocketAddr) -> io::Result<Gateway> {
    let (service_type, control) =
        find_wan_service(xml).ok_or_else(|| other("no WAN connection service"))?;
    if !service_type_ok(&service_type) {
        return Err(other("bad service type"));
    }
    let base = extract_tag(xml, "URLBase").unwrap_or_else(|| location.to_string());
    let control_url = resolve_url(&base, &control);
    let host_of = |u: &str| parse_url(u).map(|(h, _, _)| h);
    match (host_of(location), host_of(&control_url)) {
        (Some(a), Some(b)) if a == b => {}
        _ => return Err(other("control URL on another host")),
    }
    if control_url.contains(['\r', '\n', ' ']) {
        return Err(other("bad control URL"));
    }
    let local_ip = match local {
        SocketAddr::V4(a) => *a.ip(),
        SocketAddr::V6(_) => return Err(other("IPv6 gateway unsupported")),
    };
    Ok(Gateway {
        control_url,
        service_type,
        local_ip,
    })
}

fn gateway_from_location(location: &str) -> io::Result<Gateway> {
    let (status, body, local) = http_request(location, "GET", &[], None, MAX_DESCRIPTION)?;
    if status != 200 {
        return Err(other(format!("description fetch HTTP {status}")));
    }
    let xml = String::from_utf8_lossy(&body);
    gateway_from_description(location, &xml, local)
}

/// Map `port` (TCP) on the gateway to `local_ip:port`.
pub fn add_port_mapping(gw: &Gateway, port: u16, lease_secs: u32, desc: &str) -> io::Result<()> {
    let args = format!(
        "<NewRemoteHost></NewRemoteHost><NewExternalPort>{port}</NewExternalPort><NewProtocol>TCP</NewProtocol>\
         <NewInternalPort>{port}</NewInternalPort><NewInternalClient>{}</NewInternalClient><NewEnabled>1</NewEnabled>\
         <NewPortMappingDescription>{}</NewPortMappingDescription><NewLeaseDuration>{lease_secs}</NewLeaseDuration>",
        gw.local_ip,
        xml_escape(desc)
    );
    soap(gw, "AddPortMapping", &args).map(|_| ())
}

pub fn delete_port_mapping(gw: &Gateway, port: u16) -> io::Result<()> {
    let args = format!(
        "<NewRemoteHost></NewRemoteHost><NewExternalPort>{port}</NewExternalPort><NewProtocol>TCP</NewProtocol>"
    );
    soap(gw, "DeletePortMapping", &args).map(|_| ())
}

pub fn external_ip(gw: &Gateway) -> io::Result<Ipv4Addr> {
    let body = soap(gw, "GetExternalIPAddress", "")?;
    extract_tag(&body, "NewExternalIPAddress")
        .and_then(|s| s.trim().parse().ok())
        .ok_or_else(|| other("no external IP in response"))
}

fn soap(gw: &Gateway, action: &str, args: &str) -> io::Result<String> {
    let body = soap_envelope(&gw.service_type, action, args);
    let soap_action = format!("\"{}#{}\"", gw.service_type, action);
    let headers = [
        ("Content-Type", "text/xml; charset=\"utf-8\""),
        ("SOAPAction", soap_action.as_str()),
    ];
    let (status, resp, _) = http_request(
        &gw.control_url,
        "POST",
        &headers,
        Some(body.as_bytes()),
        MAX_SOAP_RESPONSE,
    )?;
    let text = String::from_utf8_lossy(&resp).into_owned();
    if status != 200 {
        let detail = extract_tag(&text, "errorDescription").unwrap_or_default();
        return Err(other(format!("{action} failed: HTTP {status} {detail}")));
    }
    Ok(text)
}

pub(crate) fn soap_envelope(service_type: &str, action: &str, args: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?>\r\n<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body>\
         <u:{action} xmlns:u=\"{service_type}\">{args}</u:{action}></s:Body></s:Envelope>"
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Extract the `LOCATION` header from an SSDP response.
pub(crate) fn parse_ssdp_location(resp: &str) -> Option<String> {
    let mut lines = resp.lines();
    let first = lines.next()?;
    if !first.starts_with("HTTP/1.") || !first.contains("200") {
        return None;
    }
    lines.find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case("location")
            .then(|| v.trim().to_string())
    })
}

/// Text content of the first `<tag>` (namespace prefixes ignored).
pub(crate) fn extract_tag(xml: &str, tag: &str) -> Option<String> {
    let mut search = 0;
    while let Some(rel) = xml[search..].find('<') {
        let start = search + rel + 1;
        let end = start + xml[start..].find('>')?;
        let name = xml[start..end].split_whitespace().next().unwrap_or("");
        let local = name.rsplit(':').next().unwrap_or(name);
        if local == tag {
            let close_rel = xml[end + 1..].find("</")?;
            return Some(xml[end + 1..end + 1 + close_rel].trim().to_string());
        }
        search = end + 1;
    }
    None
}

/// Find the first WANIPConnection/WANPPPConnection service: (type, controlURL).
pub(crate) fn find_wan_service(xml: &str) -> Option<(String, String)> {
    let mut rest = xml;
    while let Some(i) = rest.find("<service>") {
        let after = &rest[i + 9..];
        let end = after.find("</service>")?;
        let block = &after[..end];
        if let Some(st) = extract_tag(block, "serviceType") {
            if st.contains("WANIPConnection") || st.contains("WANPPPConnection") {
                if let Some(cu) = extract_tag(block, "controlURL") {
                    return Some((st, cu));
                }
            }
        }
        rest = &after[end..];
    }
    None
}

/// Split `http://host[:port]/path` into (host, port, path).
pub(crate) fn parse_url(url: &str) -> Option<(String, u16, String)> {
    let rest = url.strip_prefix("http://")?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().ok()?),
        None => (hostport, 80),
    };
    Some((host.to_string(), port, path.to_string()))
}

pub(crate) fn resolve_url(base: &str, rel: &str) -> String {
    if rel.starts_with("http://") {
        return rel.to_string();
    }
    match parse_url(base) {
        Some((h, p, _)) => {
            let sep = if rel.starts_with('/') { "" } else { "/" };
            format!("http://{h}:{p}{sep}{rel}")
        }
        None => rel.to_string(),
    }
}

/// Decode an HTTP/1.1 response: (status, body). Handles chunked bodies.
pub(crate) fn parse_http_response(raw: &[u8]) -> io::Result<(u16, Vec<u8>)> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| other("malformed HTTP response"))?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let body = &raw[split + 4..];
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| other("bad status line"))?;
    let chunked = head.lines().any(|l| {
        l.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });
    if !chunked {
        return Ok((status, body.to_vec()));
    }
    let mut out = Vec::new();
    let mut p = 0usize;
    loop {
        let rest = body.get(p..).ok_or_else(|| other("bad chunk"))?;
        let line_end = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| other("bad chunk"))?;
        let size_str = String::from_utf8_lossy(&rest[..line_end]);
        let size = usize::from_str_radix(size_str.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| other("bad chunk size"))?;
        p = p
            .checked_add(line_end + 2)
            .ok_or_else(|| other("bad chunk"))?;
        if size == 0 {
            break;
        }
        let end = p
            .checked_add(size)
            .filter(|&e| e <= body.len())
            .ok_or_else(|| other("truncated chunk"))?;
        out.extend_from_slice(&body[p..end]);
        // Each chunk ends with CRLF.
        if body.get(end..end + 2) != Some(&b"\r\n"[..]) {
            return Err(other("truncated chunk"));
        }
        p = end + 2;
    }
    Ok((status, out))
}

fn http_request(
    url: &str,
    method: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    max_response: usize,
) -> io::Result<(u16, Vec<u8>, SocketAddr)> {
    let (host, port, path) = parse_url(url).ok_or_else(|| other("unsupported URL"))?;
    // Gateways are addressed by LAN IP; never resolve names (or reach
    // anything off the LAN) on a device's say-so.
    let ip: Ipv4Addr = host.parse().map_err(|_| other("gateway host is not an IPv4 address"))?;
    if !lan_address(ip) {
        return Err(other("gateway is not on the LAN"));
    }
    if path.contains(['\r', '\n', ' ']) {
        return Err(other("bad URL path"));
    }
    let addr = SocketAddr::new(IpAddr::V4(ip), port);
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    let local = s.local_addr()?;
    let mut req =
        format!("{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str(&format!(
        "Content-Length: {}\r\n\r\n",
        body.map_or(0, |b| b.len())
    ));
    s.write_all(req.as_bytes())?;
    if let Some(b) = body {
        s.write_all(b)?;
    }
    let mut raw = Vec::new();
    // Headers on top of the body limit.
    s.take((max_response + 16 * 1024) as u64).read_to_end(&mut raw)?;
    let (status, body) = parse_http_response(&raw)?;
    Ok((status, body, local))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESC: &str = r#"<?xml version="1.0"?>
<root xmlns="urn:schemas-upnp-org:device-1-0">
 <device><deviceType>urn:schemas-upnp-org:device:InternetGatewayDevice:1</deviceType>
  <serviceList><service>
   <serviceType>urn:schemas-upnp-org:service:Layer3Forwarding:1</serviceType>
   <controlURL>/l3f</controlURL></service></serviceList>
  <deviceList><device><deviceList><device><serviceList><service>
   <serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType>
   <serviceId>urn:upnp-org:serviceId:WANIPConn1</serviceId>
   <controlURL>/ctl/IPConn</controlURL>
  </service></serviceList></device></deviceList></device></deviceList>
 </device></root>"#;

    #[test]
    fn ssdp_location() {
        let r = "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=120\r\nLocation: http://192.168.1.1:5000/rootDesc.xml\r\nST: x\r\n\r\n";
        assert_eq!(
            parse_ssdp_location(r).as_deref(),
            Some("http://192.168.1.1:5000/rootDesc.xml")
        );
        assert!(parse_ssdp_location("NOTIFY * HTTP/1.1\r\n").is_none());
    }

    #[test]
    fn description_parsing() {
        let (st, cu) = find_wan_service(DESC).unwrap();
        assert_eq!(st, "urn:schemas-upnp-org:service:WANIPConnection:1");
        assert_eq!(cu, "/ctl/IPConn");
        assert_eq!(
            resolve_url("http://192.168.1.1:5000/rootDesc.xml", &cu),
            "http://192.168.1.1:5000/ctl/IPConn"
        );
        assert_eq!(resolve_url("http://h/x", "http://o:1/c"), "http://o:1/c");
        assert_eq!(parse_url("http://h/x"), Some(("h".into(), 80, "/x".into())));
    }

    #[test]
    fn soap_and_tags() {
        let e = soap_envelope("urn:x:WANIPConnection:1", "GetExternalIPAddress", "");
        assert!(e.contains("<u:GetExternalIPAddress xmlns:u=\"urn:x:WANIPConnection:1\">"));
        let resp = "<s:Envelope><s:Body><u:GetExternalIPAddressResponse><NewExternalIPAddress>8.8.4.4</NewExternalIPAddress></u:GetExternalIPAddressResponse></s:Body></s:Envelope>";
        assert_eq!(
            extract_tag(resp, "NewExternalIPAddress").as_deref(),
            Some("8.8.4.4")
        );
        assert_eq!(xml_escape("a<b&"), "a&lt;b&amp;");
    }

    /// N-5: malformed chunked bodies error instead of panicking (audit
    /// inputs plus fuzz-style truncations).
    #[test]
    fn chunked_parser_never_panics() {
        for raw in [
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nA"[..],
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\nAAAA",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nfffffffffffffffff\r\nA",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nAB\r\n0\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nAB",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
        ] {
            assert!(parse_http_response(raw).is_err(), "{:?}", String::from_utf8_lossy(raw));
        }
        let good = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        for cut in 0..good.len() {
            let _ = parse_http_response(&good[..cut]);
        }
        let mut x: u32 = 12345;
        for _ in 0..20_000 {
            let mut v = good.to_vec();
            for _ in 0..3 {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let i = (x as usize >> 8) % v.len();
                v[i] = (x >> 16) as u8;
            }
            let _ = parse_http_response(&v);
        }
    }

    /// N-6: SSDP / description answers can't point us off the LAN or at
    /// another host, and can't inject into SOAP headers.
    #[test]
    fn upnp_ssrf_guards() {
        let gw: IpAddr = "192.168.1.1".parse().unwrap();
        assert!(location_allowed("http://192.168.1.1:5000/rootDesc.xml", gw));
        assert!(!location_allowed("http://192.168.1.2:5000/rootDesc.xml", gw));
        assert!(!location_allowed("http://8.8.8.8/x", "8.8.8.8".parse().unwrap()));
        assert!(!location_allowed("http://router.local/x", gw));
        assert!(!location_allowed("https://192.168.1.1/x", gw));
        assert!(location_allowed("http://169.254.1.1/x", "169.254.1.1".parse().unwrap()));
        let local: SocketAddr = "192.168.1.10:5555".parse().unwrap();
        let loc = "http://192.168.1.1:5000/rootDesc.xml";
        let g = gateway_from_description(loc, DESC, local).unwrap();
        assert_eq!(g.control_url, "http://192.168.1.1:5000/ctl/IPConn");
        let other_host = DESC.replace("/ctl/IPConn", "http://10.0.0.5:80/ctl");
        assert!(gateway_from_description(loc, &other_host, local).is_err());
        let base = DESC.replace("<device>", "<URLBase>http://10.0.0.5:80/</URLBase><device>");
        assert!(gateway_from_description(loc, &base, local).is_err());
        for bad in ["WANIPConnection:1\"\r\nX: y", "WANIPConnection<x>", "WANIPConnection:1\r\nX: y", "WANIP\u{1}Connection"] {
            let d = DESC.replace("urn:schemas-upnp-org:service:WANIPConnection:1", bad);
            assert!(gateway_from_description(loc, &d, local).is_err(), "{bad:?}");
        }
        // Requests only go to LAN IPv4 literals.
        assert!(http_request("http://example.com/x", "GET", &[], None, 10).is_err());
        assert!(http_request("http://8.8.8.8:1/x", "GET", &[], None, 10).is_err());
    }

    #[test]
    fn http_chunked() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        assert_eq!(
            parse_http_response(raw).unwrap(),
            (200, b"Wikipedia".to_vec())
        );
        let plain = b"HTTP/1.1 500 Internal\r\nContent-Length: 2\r\n\r\nok";
        assert_eq!(parse_http_response(plain).unwrap(), (500, b"ok".to_vec()));
    }
}
