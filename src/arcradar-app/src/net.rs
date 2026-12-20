//! 基于 WinHTTP 的阻塞式 HTTP(S) GET。
//!
//! 一次调用打开一个会话、一个连接和一个请求，读完整个响应体，再通过守卫关掉三个句柄，
//! 所以每个提前返回都不会留下任何东西。非 2xx 状态码是一个普通的 [`Response`]；只有传输
//! 层面的失败才算错误。

use std::borrow::Cow;
use std::ffi::c_void;

use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3, WINHTTP_FLAG_SECURE,
    WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS, WINHTTP_OPTION_SECURE_PROTOCOLS,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};
use windows::core::{w, PCWSTR};

const RESOLVE_MS: i32 = 5_000;
const CONNECT_MS: i32 = 10_000;
const SEND_MS: i32 = 10_000;

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

struct Url<'a> {
    secure: bool,
    host: &'a str,
    port: u16,
    /// 路径与查询串，总是以 `/` 开头。
    path: Cow<'a, str>,
}

fn parse_port(text: &str) -> Option<u16> {
    text.parse::<u16>().ok().filter(|&port| port != 0)
}

/// 拆分 `scheme://[user@]host[:port][/path][?query]`；WinHTTP 要求把这三部分分开传。
fn split_url(url: &str) -> Result<Url<'_>, String> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| format!("URL has no scheme: {url}"))?;
    let secure = match scheme.to_ascii_lowercase().as_str() {
        "https" => true,
        "http" => false,
        other => return Err(format!("unsupported URL scheme: {other}")),
    };
    let default_port = if secure { 443 } else { 80 };
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let (host, port) = if let Some(literal) = authority.strip_prefix('[') {
        let (host, after) = literal
            .split_once(']')
            .ok_or_else(|| format!("unterminated IPv6 literal in {url}"))?;
        let port = match after.strip_prefix(':') {
            Some(text) => parse_port(text).ok_or_else(|| format!("bad port in {url}"))?,
            None => default_port,
        };
        (host, port)
    } else {
        match authority.split_once(':') {
            Some((host, text)) => (
                host,
                parse_port(text).ok_or_else(|| format!("bad port in {url}"))?,
            ),
            None => (authority, default_port),
        }
    };
    if host.is_empty() {
        return Err(format!("URL has no host: {url}"));
    }
    let path = match tail.as_bytes().first() {
        None => Cow::Borrowed("/"),
        Some(b'/') => Cow::Borrowed(tail),
        Some(_) => Cow::Owned(format!("/{tail}")),
    };
    Ok(Url {
        secure,
        host,
        port,
        path,
    })
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// 请求头拼成的一个以 CRLF 结尾的块，不带结尾的 NUL。
fn header_block(headers: &[(&str, &str)]) -> Vec<u16> {
    let mut block = Vec::new();
    let mut has_encoding = false;
    for (name, value) in headers {
        has_encoding |= name.eq_ignore_ascii_case("accept-encoding");
        block.extend(name.encode_utf16());
        block.extend(": ".encode_utf16());
        block.extend(value.encode_utf16());
        block.extend("\r\n".encode_utf16());
    }
    // 不做传输压缩：响应体按原始字节读入，再按 UTF-8 JSON 解析。
    if !has_encoding {
        block.extend("Accept-Encoding: identity\r\n".encode_utf16());
    }
    block
}

/// 一次请求的三个 WinHTTP 句柄，守卫析构时按相反顺序关闭。
#[derive(Default)]
struct Handles {
    session: *mut c_void,
    connect: *mut c_void,
    request: *mut c_void,
}

impl Drop for Handles {
    fn drop(&mut self) {
        // SAFETY: 每个非空字段都是本守卫拥有且尚未关闭的句柄。
        unsafe {
            for handle in [self.request, self.connect, self.session] {
                if !handle.is_null() {
                    let _ = WinHttpCloseHandle(handle);
                }
            }
        }
    }
}

fn win32_error(what: &str) -> String {
    format!("{what} failed: {}", windows::core::Error::from_thread())
}

/// 带 `headers` 请求 `GET url`；接收超时为 `timeout_ms`。
pub fn get(url: &str, headers: &[(&str, &str)], timeout_ms: u32) -> Result<Response, String> {
    let parts = split_url(url)?;
    let host = wide(parts.host);
    let path = wide(&parts.path);
    let headers = header_block(headers);
    let receive_ms = timeout_ms.min(i32::MAX as u32) as i32;
    let protocols = (WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3)
        .to_ne_bytes();
    let redirect = WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS.to_ne_bytes();
    let mut handles = Handles::default();

    // SAFETY: 每次调用都是按文档参数使用的 WinHTTP 入口函数；这些宽字符串一直活到本函数
    // 结束，比每一个读取它们的调用都久。
    unsafe {
        // 标志为 0：WINHTTP_FLAG_SECURE_DEFAULTS 会把会话强制成异步。
        let session = WinHttpOpen(
            w!("ArcRadar"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err(win32_error("WinHttpOpen"));
        }
        handles.session = session;
        WinHttpSetOption(
            Some(session.cast_const()),
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            Some(&protocols),
        )
        .map_err(|e| format!("WinHttpSetOption(SECURE_PROTOCOLS) failed: {e}"))?;

        let connect = WinHttpConnect(session, PCWSTR::from_raw(host.as_ptr()), parts.port, 0);
        if connect.is_null() {
            return Err(win32_error("WinHttpConnect"));
        }
        handles.connect = connect;

        let flags = if parts.secure {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let request = WinHttpOpenRequest(
            connect,
            w!("GET"),
            PCWSTR::from_raw(path.as_ptr()),
            w!("HTTP/1.1"),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        );
        if request.is_null() {
            return Err(win32_error("WinHttpOpenRequest"));
        }
        handles.request = request;

        WinHttpSetOption(
            Some(request.cast_const()),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect),
        )
        .map_err(|e| format!("WinHttpSetOption(REDIRECT_POLICY) failed: {e}"))?;
        // 超时设置在请求句柄上；这是每个 WinHTTP 版本都接受的句柄。
        WinHttpSetTimeouts(request, RESOLVE_MS, CONNECT_MS, SEND_MS, receive_ms)
            .map_err(|e| format!("WinHttpSetTimeouts failed: {e}"))?;
        WinHttpSendRequest(request, Some(&headers), None, 0, 0, 0)
            .map_err(|e| format!("WinHttpSendRequest failed: {e}"))?;
        WinHttpReceiveResponse(request, std::ptr::null_mut())
            .map_err(|e| format!("WinHttpReceiveResponse failed: {e}"))?;

        let mut status = 0u32;
        let mut status_len = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("WinHttpQueryHeaders(STATUS_CODE) failed: {e}"))?;

        let mut body: Vec<u8> = Vec::new();
        loop {
            let mut available = 0u32;
            WinHttpQueryDataAvailable(request, &mut available)
                .map_err(|e| format!("WinHttpQueryDataAvailable failed: {e}"))?;
            if available == 0 {
                break;
            }
            let filled = body.len();
            body.resize(filled + available as usize, 0);
            let mut read = 0u32;
            let result = WinHttpReadData(
                request,
                body.as_mut_ptr().add(filled).cast(),
                available,
                &mut read,
            );
            body.truncate(filled + read as usize);
            // 读到一半的短读会保留已到达的部分；读到零意味着流已经结束，继续循环会永远空转。
            if result.is_err() {
                return Err(format!("WinHttpReadData failed: {}", result.unwrap_err()));
            }
            if read == 0 {
                break;
            }
        }
        Ok(Response {
            status: status.min(u32::from(u16::MAX)) as u16,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_urls_into_winhttp_parts() {
        let url = split_url("https://arc-api.qq.com/arc-web-mp-server/mp/api/wiki/getMapEventList")
            .unwrap();
        assert!(url.secure);
        assert_eq!(url.host, "arc-api.qq.com");
        assert_eq!(url.port, 443);
        assert_eq!(url.path, "/arc-web-mp-server/mp/api/wiki/getMapEventList");

        let url = split_url("HTTP://user:pw@127.0.0.1:8080").unwrap();
        assert!(!url.secure);
        assert_eq!((url.host, url.port, &*url.path), ("127.0.0.1", 8080, "/"));

        let url = split_url("https://[::1]:8443/a?b=c").unwrap();
        assert_eq!((url.host, url.port, &*url.path), ("::1", 8443, "/a?b=c"));

        let url = split_url("http://host?x=1").unwrap();
        assert_eq!(&*url.path, "/?x=1");
    }

    #[test]
    fn rejects_urls_without_a_usable_origin() {
        for bad in [
            "arc-api.qq.com/x",
            "ftp://host/x",
            "https://",
            "https://host:0/x",
            "https://host:99999/x",
            "https://[::1/x",
        ] {
            assert!(split_url(bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn a_refused_connection_is_an_error() {
        // 一个没有任何东西监听的端口：连接立刻被拒绝，对调用方来说网络不可达就是这个样子。
        // 它们会把这个错误变成「排期不可用」或者保留旧标记，所以它必须是一个错误，而不是
        // 一个响应、一次 panic 或一次等待：等待由请求自己的接收超时兜底。
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a free port");
            listener.local_addr().expect("the bound address").port()
        };
        let r = get(&format!("http://127.0.0.1:{port}/x"), &[], 2_000);
        assert!(r.is_err(), "a refused connection must be an error, got {:?}", r.err());
    }

    #[test]
    fn identity_encoding_is_added_once() {
        let block = header_block(&[("referer", "https://arc.qq.com/")]);
        let text = String::from_utf16(&block).unwrap();
        assert_eq!(text, "referer: https://arc.qq.com/\r\nAccept-Encoding: identity\r\n");

        let block = header_block(&[("Accept-Encoding", "gzip")]);
        let text = String::from_utf16(&block).unwrap();
        assert_eq!(text, "Accept-Encoding: gzip\r\n");
    }
}
