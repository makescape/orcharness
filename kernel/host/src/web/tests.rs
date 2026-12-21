use super::*;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::thread;

fn server(
    respond: impl FnOnce(&mut TcpStream) + Send + 'static,
) -> Option<(FetchConfig, SocketAddr, thread::JoinHandle<()>)> {
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(listener) => listener,
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            orcharness_kernel_sandbox::testing::skip(format!(
                "the runner forbids the local socket: {error}"
            ));
            return None;
        }
        Err(error) => panic!("loopback listener: {error}"),
    };
    let addr = listener.local_addr().unwrap();
    let config = FetchConfig {
        timeout: TIMEOUT,
        loopback: Some(addr),
    };
    let thread = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let (mut stream, _) = loop {
            match listener.accept() {
                Ok(accepted) => break accepted,
                Err(error)
                    if error.kind() == ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("no fetch connection: {error}"),
            }
        };
        // macOS can inherit the listener's nonblocking mode on accept.
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut line = String::new();
        reader.read_line(&mut line).expect("read request line");
        assert!(line.starts_with("GET /"), "invalid request line: {line:?}");
        loop {
            line.clear();
            let bytes = reader.read_line(&mut line).expect("read request header");
            assert_ne!(bytes, 0, "client closed before the end of the request head");
            if line == "\r\n" {
                break;
            }
        }
        respond(&mut stream);
        if let Err(error) = stream.shutdown(Shutdown::Write) {
            assert!(peer_closed(error.kind()), "close response: {error}");
        }
    });
    Some((config, addr, thread))
}

fn peer_closed(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::NotConnected
    )
}

fn reply(stream: &mut TcpStream, kind: &str, body: &str) {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    ).unwrap();
}

const HTML: &str = "<title>Example</title><p>Read &amp; follow <a href='/target'>this link</a>.</p>\
                    <script>ignored '<p>still ignored</p>'</script><style>hidden</style><div>After</div>";

#[test]
fn fetch_html_keeps_resolved_links_and_drops_script_and_style() {
    let Some((config, addr, thread)) =
        server(|stream| reply(stream, "text/html; charset=utf-8", HTML))
    else {
        return;
    };
    let url = format!("http://{addr}/article");
    let page = config.run(&url, 20000, &|| false).unwrap();
    thread.join().unwrap();
    assert_eq!(
        (page.status, page.url.as_str(), page.content_type.as_str()),
        (200, url.as_str(), "text/html; charset=utf-8")
    );
    assert!(page
        .text
        .contains(&format!("Read & follow this link <http://{addr}/target>")));
    assert!(page.text.contains("After"));
    assert!(!page.text.contains("ignored") && !page.text.contains("hidden"));
    assert!(!page.truncated);
}

#[tokio::test]
async fn html_projection_decodes_entities_and_bounds_unicode_characters() {
    let url = Url::parse("https://example.test/article").unwrap();
    let (text, cut) = html::readable(HTML, &url, 20000).await;
    assert!(text.contains("Read & follow this link <https://example.test/target>"));
    assert!(text.contains("After"));
    assert!(!text.contains("ignored") && !text.contains("hidden") && !cut);
    let (text, cut) = html::readable("<p>é🙂犬</p>", &url, 2).await;
    assert_eq!((text.as_str(), cut), ("é🙂", true));
}

#[test]
fn fetch_cuts_text_by_characters_and_marks_the_cut() {
    let Some((config, addr, thread)) = server(|stream| reply(stream, "text/plain", "é🙂犬"))
    else {
        return;
    };
    let page = config
        .run(&format!("http://{addr}/"), 2, &|| false)
        .unwrap();
    thread.join().unwrap();
    assert!(page.truncated);
    assert_eq!(page.text, format!("é🙂{CUT}"));
}

#[test]
fn every_redirect_rechecks_the_destination() {
    let Some((config, addr, thread)) = server(|stream| {
        stream
            .write_all(
                b"HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/metadata\r\n\
                  Content-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
    }) else {
        return;
    };
    let error = config
        .run(&format!("http://{addr}/"), 20, &|| false)
        .unwrap_err();
    thread.join().unwrap();
    assert!(error.contains("refused address"), "{error}");
}

#[test]
fn fetch_refuses_non_public_addresses_before_connecting() {
    for host in [
        "127.1",
        "10.2.3.4",
        "192.168.0.1",
        "172.31.0.1",
        "100.100.100.200",
        "168.63.129.16",
        "169.254.169.254",
        "[::1]",
        "[fe80::1]",
        "[fd00:ec2::254]",
        "[::ffff:a00:1]",
        "[2002:a00:1::1]",
    ] {
        let error = fetch(&format!("http://{host}"), 20, &|| false).unwrap_err();
        assert!(error.contains("refused address"), "{host}: {error}");
    }
    assert!(public_address("8.8.8.8".parse().unwrap()));
    assert!(public_address("2606:4700:4700::1111".parse().unwrap()));
}

#[test]
fn fetch_refuses_other_schemes_and_url_credentials() {
    assert!(fetch("file:///etc/hosts", 20, &|| false)
        .unwrap_err()
        .contains("HTTP and HTTPS"));
    assert!(fetch("https://user:pass@example.test", 20, &|| false)
        .unwrap_err()
        .contains("credentials"));
}

#[test]
fn fetch_refuses_non_text_responses() {
    let Some((config, addr, thread)) = server(|stream| reply(stream, "image/png", "pixels")) else {
        return;
    };
    let error = config
        .run(&format!("http://{addr}/"), 20, &|| false)
        .unwrap_err();
    thread.join().unwrap();
    assert!(error.contains("not supported text"), "{error}");
}

#[test]
fn fetch_deadline_includes_reading_the_body() {
    let Some((mut config, addr, thread)) = server(|stream| {
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\
                  Connection: close\r\n\r\na",
            )
            .unwrap();
        thread::sleep(Duration::from_millis(500));
    }) else {
        return;
    };
    config.timeout = Duration::from_millis(200);
    let error = config
        .run(&format!("http://{addr}/"), 20, &|| false)
        .unwrap_err();
    thread.join().unwrap();
    assert!(error.contains("timed out"), "{error}");
}

#[test]
fn fetch_checks_the_body_cap_with_and_without_content_length() {
    for chunked in [false, true] {
        let Some((config, addr, thread)) = server(move |stream| {
            if chunked {
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\
                          Connection: close\r\n\r\n",
                    )
                    .unwrap();
                let chunk = "a".repeat(65536);
                let frame = format!("{:x}\r\n{chunk}\r\n", chunk.len());
                let frames = std::iter::repeat_n(frame.as_bytes(), MAX_BODY / chunk.len())
                    .chain([b"1\r\na\r\n0\r\n\r\n".as_slice()]);
                for frame in frames {
                    match stream.write_all(frame) {
                        Ok(()) => {}
                        // The client can close the connection as soon as it rejects the body.
                        Err(error) if peer_closed(error.kind()) => break,
                        Err(error) => panic!("write chunked response: {error}"),
                    }
                }
            } else {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n",
                    MAX_BODY + 1
                )
                .unwrap();
            }
        }) else {
            return;
        };
        let error = config
            .run(&format!("http://{addr}/"), 20, &|| false)
            .unwrap_err();
        thread.join().unwrap();
        assert!(error.contains("2 MiB body limit"), "{error}");
    }
}
