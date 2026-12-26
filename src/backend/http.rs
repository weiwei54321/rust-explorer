//! 自訂插件的連網（WinHTTP）。只能用 https 連到檔頭寫明的網域；不帶登入資訊，也連不到區域網路。

use std::ffi::c_void;
use std::net::{IpAddr, Ipv6Addr, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL};
use windows::Win32::Networking::WinHttp::*;
use windows::core::{HSTRING, PCWSTR, Result as WinResult, w};

pub const MAX_BODY: usize = 10 << 20;
const REDIRECTS: usize = 5;

#[derive(Clone)]
pub struct Reply {
    pub status: u32,
    pub kind: String,
    pub body: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
struct Url {
    host: String,
    port: u16,
    /// 路徑與查詢，已經編碼過
    path: String,
}

/// 檔頭可以寫的網域：要有「.」、不能是 IP；`*.example.com` 代表所有子網域。
pub fn good_host(h: &str) -> bool {
    let h = h.strip_prefix("*.").unwrap_or(h);
    let labels: Vec<&str> = h.split('.').collect();
    let label = |l: &&str| {
        !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let top = labels.last().copied().unwrap_or_default().to_ascii_lowercase();
    labels.len() >= 2
        && h.len() <= 253
        && labels.iter().all(label)
        && !top.starts_with(|c: char| c.is_ascii_digit())
        && !["local", "localhost", "internal", "lan", "home", "corp", "arpa", "test", "invalid", "onion"].contains(&top.as_str())
}

pub fn allowed(host: &str, list: &[String]) -> bool {
    list.iter().any(|a| match a.strip_prefix("*.") {
        Some(base) => host.len() > base.len() + 1 && host.ends_with(base) && host.as_bytes()[host.len() - base.len() - 1] == b'.',
        None => a == host,
    })
}

/// 網址裡不能直接出現的字元改成 %XX；`all` 連保留字元也編碼，給查詢參數用。
pub fn encode(s: &str, all: bool) -> String {
    let keep = |b: u8| b.is_ascii_alphanumeric() || b"-._~".contains(&b) || !all && b"/?&=%+:@!$'()*,;[]".contains(&b);
    s.bytes().map(|b| if keep(b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}

fn parse(u: &str) -> Option<Url> {
    if u.len() > 8000 || u.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
        return None;
    }
    let rest = u.get(..8).filter(|s| s.eq_ignore_ascii_case("https://")).map(|_| &u[8..])?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, path) = rest.split_at(end);
    let host = host.strip_suffix(":443").unwrap_or(host).to_ascii_lowercase();
    if !good_host(&host) || host.starts_with('*') {
        return None;
    }
    let path = path.split('#').next().unwrap_or_default();
    let slash = if path.starts_with('/') { "" } else { "/" };
    Some(Url { host, port: 443, path: format!("{slash}{}", encode(path, false)) })
}

/// 轉址的目的地可能是完整網址，也可能只有路徑
fn redirect(from: &Url, to: &str) -> Option<Url> {
    if to.starts_with("//") {
        parse(&format!("https:{to}"))
    } else if to.starts_with('/') {
        parse(&format!("https://{}{to}", from.host)).map(|u| Url { port: from.port, ..u })
    } else if to.contains("://") {
        parse(to)
    } else {
        let dir = from.path.split('?').next().unwrap_or("/").rsplit_once('/').map_or("", |d| d.0);
        parse(&format!("https://{}{dir}/{to}", from.host))
    }
}

/// 不是公開網際網路上的位址：本機、區域網路、保留區段
fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let [x, y, z, _] = a.octets();
            a.is_private() || a.is_loopback() || a.is_link_local() || a.is_multicast() || x == 0 || x >= 240
                || x == 100 && (64..128).contains(&y)
                || x == 198 && (y == 18 || y == 19 || y == 51 && z == 100)
                || x == 192 && y == 0 && (z == 0 || z == 2)
                || x == 203 && y == 0 && z == 113
        }
        IpAddr::V6(a) => {
            let s = a.segments();
            // 內嵌 IPv4 的寫法也要看裡面那個位址
            let inner = a.to_ipv4_mapped().or_else(|| {
                let v4 = |h: u16, l: u16| Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, h, l).to_ipv4_mapped();
                match s {
                    [0x64, 0xff9b, 0, 0, 0, 0, h, l] => v4(h, l),
                    [0x2002, h, l, ..] => v4(h, l),
                    _ => None,
                }
            });
            // 只有 2000::/3 是公開的
            inner.is_some_and(|v| private(v.into())) || inner.is_none() && (s[0] & 0xe000 != 0x2000 || s[0] == 0x2001 && (s[1] < 0x200 || s[1] == 0xdb8))
        }
    }
}

fn check_address(host: &str) -> Result<(), String> {
    let all: Vec<_> = (host, 443).to_socket_addrs().map_err(|_| trf!("找不到網站「{}」", host))?.collect();
    if all.is_empty() {
        return Err(trf!("找不到網站「{}」", host));
    }
    if all.iter().any(|a| private(a.ip())) {
        return Err(trf!("「{}」指向你的電腦或區域網路，已經擋下", host));
    }
    Ok(())
}

/// 系統的 SOCKADDR 是不是直接連到私有位址。經由公司的 Proxy 時連到的是 Proxy，它的埠號不會是 443。
fn rebound(a: &[u8]) -> bool {
    let port = u16::from_be_bytes([a[2], a[3]]);
    let ip: IpAddr = match u16::from_ne_bytes([a[0], a[1]]) {
        2 => <[u8; 4]>::try_from(&a[4..8]).unwrap_or_default().into(),
        23 => <[u8; 16]>::try_from(&a[8..24]).unwrap_or_default().into(),
        _ => return false,
    };
    port == 443 && private(ip)
}

struct Handle(*mut c_void);
impl Handle {
    fn new(p: *mut c_void) -> WinResult<Self> {
        if p.is_null() { Err(windows::core::Error::from_thread()) } else { Ok(Handle(p)) }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { _ = WinHttpCloseHandle(self.0) };
    }
}

pub struct Request {
    pub url: String,
    /// None = GET
    pub body: Option<Vec<u8>>,
    pub headers: Vec<(String, String)>,
    pub hosts: Vec<String>,
    pub deadline: Instant,
}

/// 會改變連線方式或冒充瀏覽器登入狀態的標頭不給腳本設定
fn good_header(k: &str, v: &str) -> bool {
    const NO: [&str; 9] =
        ["host", "cookie", "content-length", "transfer-encoding", "connection", "proxy-authorization", "upgrade", "te", "expect"];
    !k.is_empty()
        && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && v.bytes().all(|b| (b' '..=b'~').contains(&b))
        && v.len() <= 8000
        && !NO.contains(&k.to_ascii_lowercase().as_str())
}

/// 不是給插件用的時候可以改的部分；其他限制都一樣
pub struct Limits {
    /// 回應最多幾個位元組
    pub max: usize,
    pub agent: &'static str,
    /// 每收一段就更新已收到的位元組數
    pub seen: Option<Arc<AtomicU64>>,
    /// 不檢查位址是不是私有的。有些代理軟體把所有網域都對應到保留位址；只給網域寫死在程式裡的用途。
    pub any_address: bool,
}

/// 插件一律用這組
const PLUGIN: Limits = Limits { max: MAX_BODY, agent: "RustExplorer-Plugin", seen: None, any_address: false };

/// 插件連網
pub fn fetch(r: Request) -> Result<Reply, String> {
    download(r, PLUGIN)
}

pub fn download(r: Request, l: Limits) -> Result<Reply, String> {
    let end = r.deadline;
    timed(end, move || follow(&r, &l))
}

/// 查網域和連線都可能卡住，各自的逾時加起來也會超過期限，所以在另一條執行緒做，時間到就不等了。
fn timed<T: Send + 'static>(end: Instant, work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || tx.send(work()));
    rx.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| Err(tr!("等太久了").into()))
}

fn follow(r: &Request, l: &Limits) -> Result<Reply, String> {
    let mut url = parse(&r.url).ok_or(trf!("只能連到一般的 https 網址：{}", r.url.chars().take(100).collect::<String>()))?;
    if let Some((k, _)) = r.headers.iter().find(|(k, v)| !good_header(k, v)) {
        return Err(trf!("不能設定標頭「{}」", k));
    }
    if r.body.as_ref().is_some_and(|b| b.len() > MAX_BODY) {
        return Err(tr!("要送出的內容太大").into());
    }
    let first = url.host.clone();
    let mut body = r.body.as_deref();
    for _ in 0..=REDIRECTS {
        if !allowed(&url.host, &r.hosts) {
            return Err(trf!("「{}」不在允許連線的網站裡，已經擋下", url.host));
        }
        if !l.any_address {
            check_address(&url.host)?;
        }
        // 換了網站就不再送出標頭，裡面可能有金鑰
        let headers = if url.host == first { r.headers.as_slice() } else { &[] };
        let (reply, to) = send(&url, body, headers, r.deadline, l).map_err(|e| trf!("無法連到「{}」：{}", url.host, e))?;
        let Some(to) = to.filter(|_| matches!(reply.status, 301 | 302 | 303 | 307 | 308)) else { return Ok(reply) };
        let next = redirect(&url, &to).ok_or(trf!("「{}」要轉到不允許的網址，已經擋下", url.host))?;
        if !matches!(reply.status, 307 | 308) {
            body = None;
        } else if next.host != url.host && body.is_some() {
            return Err(trf!("「{}」要把送出的內容轉到別的網站，已經擋下", url.host));
        }
        url = next;
    }
    Err(tr!("轉址太多次").into())
}

fn send(u: &Url, body: Option<&[u8]>, headers: &[(String, String)], deadline: Instant, l: &Limits) -> Result<(Reply, Option<String>), String> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(tr!("等太久了").into());
    }
    unsafe { exchange(u, body, headers, deadline, left, l) }.map_err(|e| {
        if Instant::now() >= deadline || e.code().0 as u32 == 0x8007_2EE2 {
            tr!("等太久了").into()
        } else if e == windows::core::Error::empty() {
            tr!("回應太大").to_owned()
        } else {
            // 系統的錯誤訊息常是空的，至少給代碼
            let m = e.message();
            if m.is_empty() { format!("{:#010x}", e.code().0) } else { m }
        }
    })
}

unsafe fn exchange(u: &Url, body: Option<&[u8]>, headers: &[(String, String)], deadline: Instant, left: Duration, l: &Limits) -> WinResult<(Reply, Option<String>)> {
    unsafe {
        let set = |h: &Handle, o: u32, v: u32| WinHttpSetOption(Some(h.0), o, Some(&v.to_ne_bytes()));
        // 系統較舊時沒有自動偵測 Proxy
        let open = |access| Handle::new(WinHttpOpen(&HSTRING::from(l.agent), access, PCWSTR::null(), PCWSTR::null(), 0));
        let session = open(WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY).or_else(|_| open(WINHTTP_ACCESS_TYPE_DEFAULT_PROXY))?;
        let ms = left.as_millis().clamp(1, 10_000) as i32;
        WinHttpSetTimeouts(session.0, ms, ms, ms, ms)?;
        let conn = Handle::new(WinHttpConnect(session.0, &HSTRING::from(&u.host), u.port, 0))?;
        let verb = if body.is_some() { w!("POST") } else { w!("GET") };
        let req = Handle::new(WinHttpOpenRequest(
            conn.0,
            verb,
            &HSTRING::from(&u.path),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        // 設不成就不連，不能退回會自動登入或自己轉址的做法
        set(&req, WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER)?;
        set(&req, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_DISABLE_COOKIES)?;
        set(&req, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_DISABLE_AUTHENTICATION)?;
        let _ = set(&req, WINHTTP_OPTION_AUTOLOGON_POLICY, WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH);
        // 不要求 deflate：Windows 解不開合乎標準的（zlib 開頭）那種，會讀到一半回報「操作已中止」
        let _ = set(&req, WINHTTP_OPTION_DECOMPRESSION, WINHTTP_DECOMPRESSION_FLAG_GZIP);
        #[cfg(test)]
        tests::loosen(&req);

        let lines: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
        let wide: Vec<u16> = lines.encode_utf16().collect();
        let n = body.map_or(0, <[u8]>::len) as u32;
        WinHttpSendRequest(req.0, (!wide.is_empty()).then_some(&wide), None, 0, n, 0)?;
        // 連線時系統會再查一次網域，可能得到和剛才檢查時不同的位址；送出內容前再看實際連到哪裡
        let mut info = WINHTTP_CONNECTION_INFO { cbSize: size_of::<WINHTTP_CONNECTION_INFO>() as u32, ..Default::default() };
        let mut size = info.cbSize;
        if !l.any_address && WinHttpQueryOption(req.0, WINHTTP_OPTION_CONNECTION_INFO, Some((&raw mut info).cast()), &mut size).is_ok() {
            let raw = std::slice::from_raw_parts((&raw const info.RemoteAddress).cast::<u8>(), 28);
            if rebound(raw) {
                return Err(E_ACCESSDENIED.into());
            }
        }
        if let Some(mut b) = body {
            while !b.is_empty() {
                let mut sent = 0;
                WinHttpWriteData(req.0, Some(b.as_ptr().cast()), b.len() as u32, &mut sent)?;
                b = b.get(sent as usize..).filter(|_| sent > 0).ok_or(E_FAIL)?;
            }
        }
        WinHttpReceiveResponse(req.0, std::ptr::null_mut())?;

        let (mut status, mut size) = (0u32, 4u32);
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast()),
            &mut size,
            std::ptr::null_mut(),
        )?;
        let text = |what| {
            let mut b = vec![0u16; 8192];
            let mut n = b.len() as u32 * 2;
            WinHttpQueryHeaders(req.0, what, PCWSTR::null(), Some(b.as_mut_ptr().cast()), &mut n, std::ptr::null_mut()).ok()?;
            Some(String::from_utf16_lossy(&b[..n as usize / 2]))
        };
        let (kind, to) = (text(WINHTTP_QUERY_CONTENT_TYPE).unwrap_or_default(), text(WINHTTP_QUERY_LOCATION));

        let mut out = vec![];
        let mut chunk = vec![0u8; 64 << 10];
        loop {
            let mut n = 0;
            WinHttpReadData(req.0, chunk.as_mut_ptr().cast(), chunk.len() as u32, &mut n)?;
            if n == 0 {
                break;
            }
            out.extend_from_slice(&chunk[..n as usize]);
            if let Some(s) = &l.seen {
                s.store(out.len() as u64, Relaxed);
            }
            if out.len() > l.max {
                return Err(windows::core::Error::empty());
            }
            if Instant::now() >= deadline {
                return Err(windows::core::HRESULT(0x8007_2EE2_u32 as i32).into());
            }
        }
        Ok((Reply { status, kind, body: out }, to))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 只給手動測試：接受自簽憑證。
    pub(super) unsafe fn loosen(req: &Handle) {
        if std::env::var_os("HTTP_TEST_PORT").is_some() {
            let _ = unsafe { WinHttpSetOption(Some(req.0), WINHTTP_OPTION_SECURITY_FLAGS, Some(&0x3300u32.to_ne_bytes())) };
        }
    }

    #[test]
    fn only_plain_https_urls() {
        let ok = parse("https://API.example.com/a b".replace(' ', "/").as_str()).unwrap();
        assert_eq!((ok.host.as_str(), ok.path.as_str()), ("api.example.com", "/a/b"));
        assert_eq!(parse("https://example.com?q=甲#x").unwrap().path, "/?q=%E7%94%B2");
        for u in [
            "http://example.com/", "https://127.0.0.1/", "https://[::1]/", "https://localhost/", "https://router.local/", "https://nas/",
            "https://a@example.com/", "https://example.com:8080/", "https://example.com\\@evil.com/", "https://2130706433/", "https://1.2.3/",
            "https://example.com/a\r\nHost: x", "file:///c:/", "https://", "https://0x7f.1/", "https://exa%6dple.com/",
        ] {
            assert_eq!(parse(u), None, "{u}");
        }
    }

    #[test]
    fn hosts_must_be_declared() {
        let l = vec!["example.com".to_owned(), "*.api.net".to_owned()];
        for h in ["example.com", "a.api.net", "a.b.api.net"] {
            assert!(allowed(h, &l), "{h}");
        }
        for h in ["www.example.com", "example.com.evil.com", "api.net", "xapi.net", "evilexample.com"] {
            assert!(!allowed(h, &l), "{h}");
        }
        assert!(good_host("*.example.com") && !good_host("*.com") && !good_host("*") && !good_host("10.0.0.1"));
    }

    #[test]
    fn private_addresses() {
        for a in [
            "127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "0.0.0.0", "100.64.0.1", "224.0.0.1", "255.255.255.255", "192.0.0.1", "192.0.2.5",
            "::1", "::", "fe80::1", "fc00::1", "::ffff:127.0.0.1", "::ffff:10.0.0.1", "64:ff9b::a00:1", "2002:7f00:1::", "2001:db8::1", "ff02::1", "::7f00:1",
        ] {
            assert!(private(a.parse().unwrap()), "{a}");
        }
        for a in ["1.1.1.1", "8.8.8.8", "140.112.8.116", "2606:4700:4700::1111", "::ffff:1.1.1.1", "192.0.78.9", "192.0.73.2"] {
            assert!(!private(a.parse().unwrap()), "{a}");
        }
        assert!(check_address("localhost").is_err());
        // 只有更新可以略過位址檢查；`localhost` 就算寫在允許的網域裡也不連
        assert!(!PLUGIN.any_address);
        let r = Request {
            url: "https://localhost/".into(),
            body: None,
            headers: vec![],
            hosts: vec!["localhost".into()],
            deadline: Instant::now() + Duration::from_secs(5),
        };
        assert!(fetch(r).is_err());
    }

    #[test]
    fn address_is_checked_after_connecting() {
        let v4 = |ip: [u8; 4], port: u16| {
            let mut a = [0u8; 28];
            a[0] = 2;
            a[2..4].copy_from_slice(&port.to_be_bytes());
            a[4..8].copy_from_slice(&ip);
            a
        };
        assert!(rebound(&v4([192, 168, 1, 1], 443)) && !rebound(&v4([1, 1, 1, 1], 443)) && !rebound(&v4([10, 0, 0, 1], 8080)));
        let mut v6 = [0u8; 28];
        (v6[0], v6[2], v6[3], v6[23]) = (23, 1, 187, 1);
        assert!(rebound(&v6));
    }

    #[test]
    fn redirects_are_checked_again() {
        let from = parse("https://example.com/a/b?c").unwrap();
        assert_eq!(redirect(&from, "/x").unwrap().path, "/x");
        assert_eq!(redirect(&from, "x").unwrap().path, "/a/x");
        assert_eq!(redirect(&from, "//cdn.net/x").unwrap().host, "cdn.net");
        for to in ["http://example.com/", "https://127.0.0.1/", "https://localhost/", "file:///c:/", "//10.0.0.1/"] {
            assert_eq!(redirect(&from, to), None, "{to}");
        }
    }

    #[test]
    fn headers() {
        assert!(good_header("Authorization", "Bearer x") && good_header("X-A_b", ""));
        assert!(!good_header("Host", "x") && !good_header("cookie", "x") && !good_header("A", "x\r\nB: y") && !good_header("A:", "") && !good_header("A", "甲"));
        assert_eq!(encode("a b/甲&", true), "a%20b%2F%E7%94%B2%26");
    }

    /// 需要本機的測試伺服器：HTTP_TEST_PORT=埠號，路徑 /ok、/redirect、/big、/slow、/echo
    #[test]
    #[ignore]
    fn real_exchange() {
        let port = std::env::var("HTTP_TEST_PORT").unwrap().parse().unwrap();
        let get = |p: &str, body: Option<&[u8]>, secs| {
            let u = Url { host: "localhost".into(), port, path: p.into() };
            let (end, body) = (Instant::now() + Duration::from_secs(secs), body.map(<[u8]>::to_vec));
            timed(end, move || send(&u, body.as_deref(), &[("X-Key".into(), "abc".into())], end, &PLUGIN))
        };
        let (r, _) = get("/ok", None, 10).unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, b"hello".as_slice()));
        let (r, _) = get("/echo", Some(b"data"), 10).unwrap();
        assert_eq!(String::from_utf8_lossy(&r.body), "POST abc data cookie=None");
        let (r, to) = get("/redirect", None, 10).unwrap();
        assert_eq!((r.status, to.as_deref()), (302, Some("https://127.0.0.1/secret")));
        // 前一個回應設了 cookie，不可以帶過來
        let (r, _) = get("/echo", Some(b"x"), 10).unwrap();
        assert!(r.body.ends_with(b"cookie=None"));
        assert!(get("/big", None, 20).is_err());
        let t = Instant::now();
        assert!(get("/slow", None, 2).is_err() && t.elapsed() < Duration::from_secs(6));
    }
}
