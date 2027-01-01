use std::time::Duration;
use switcher_remote::{sharing::*, AccessError, DeviceToken};

fn at(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

#[test]
fn one_time_codes_and_independent_revocation_across_networks() {
    let mut host = SharingManager::default();
    assert!(matches!(host.issue_code(at(0)), Err(AccessError::Disabled)));
    host.set_enabled(true);
    let expired = host.issue_code(at(0)).unwrap();
    assert!(host.pair(Network::Local, &expired, "old", at(300)).is_err());
    let code = host.issue_code(at(301)).unwrap();
    assert!(host
        .pair(Network::Tailnet, &code, "first", at(302))
        .is_err());
    assert!(host.pair(Network::Local, "bad", "first", at(302)).is_err());
    let local = host.pair(Network::Local, &code, "first", at(302)).unwrap();
    assert!(host.pair(Network::Local, &code, "second", at(302)).is_err());
    let second = host.issue_code(at(303)).unwrap();
    host.set_tailnet(true).unwrap();
    let tail = host
        .pair(Network::Tailnet, &second, "second", at(304))
        .unwrap();
    assert_eq!(host.devices().count(), 2);
    for action in [HostAction::Remove, HostAction::Import] {
        assert_eq!(
            host.execute(Network::Local, &local, action, |_| panic!()),
            Err::<(), _>(AccessError::LocalOnly)
        );
    }
    assert_eq!(
        host.execute(Network::Tailnet, &tail, HostAction::Enroll, |a| a),
        Ok(HostAction::Enroll)
    );
    let first = host
        .devices()
        .find(|d| d.name == "first")
        .unwrap()
        .id
        .clone();
    host.revoke(&first).unwrap();
    assert_eq!(
        host.execute(Network::Local, &local, HostAction::Select, |_| panic!()),
        Err::<(), _>(AccessError::Revoked)
    );
    let token = DeviceToken::from_wire(tail.as_str().into());
    assert!(host
        .execute(Network::Tailnet, &token, HostAction::Select, |_| ())
        .is_ok());
    host.set_tailnet(false).unwrap();
    assert!(host
        .execute(Network::Tailnet, &tail, HostAction::Refresh, |_| ())
        .is_err());
    host.set_enabled(false);
    assert!(!host.discoverable(Network::Local));
}

#[test]
fn fallback_deadline_and_two_distinct_consecutive_checks_preserve_local_context() {
    let context = WorkingContext {
        directory: "/work/project".into(),
        tools: vec!["/work/tools".into()],
        settings: serde_json::json!({"local":true}),
    };
    let mut client = Client::connected(context.clone());
    let ticket = client.select_on_host().unwrap();
    client.health(at(3), false);
    client.health(at(32), false);
    assert_eq!(client.mode(), Mode::Unreachable { since: at(3) });
    assert!(client.select_on_host().is_err());
    client.tick(at(33));
    assert_eq!(client.mode(), Mode::Fallback { successes: 0 });
    client.health(at(34), true);
    client.health(at(34), true);
    assert_eq!(client.mode(), Mode::Fallback { successes: 1 });
    client.health(at(35), false);
    client.health(at(36), true);
    assert_eq!(client.mode(), Mode::Fallback { successes: 1 });
    client.health(at(37), true);
    assert_eq!(client.mode(), Mode::Host);
    assert_eq!(
        client.accept_selection(ticket, || panic!()),
        Err::<(), _>(AccessError::Stale)
    );
    let fresh = client.select_on_host().unwrap();
    assert_eq!(client.accept_selection(fresh, || 42), Ok(42));
    client.work_locally();
    client.health(at(38), true);
    client.health(at(39), true);
    assert_eq!(client.mode(), Mode::Local);
    assert_eq!(client.context(), &context);
}

#[test]
fn sharing_snapshot_keeps_digest_and_revocation_but_drops_invitation() {
    use sha2::{Digest, Sha256};
    let mut host = SharingManager::default();
    host.set_enabled(true);
    host.set_tailnet(true).unwrap();
    let issue = |host: &mut SharingManager, name| {
        let code = host.issue_code(at(1)).unwrap();
        host.pair(Network::Local, &code, name, at(2)).unwrap()
    };
    let active = issue(&mut host, "laptop");
    let retired = issue(&mut host, "desktop");
    let id = host
        .devices()
        .find(|d| d.name == "desktop")
        .unwrap()
        .id
        .clone();
    host.revoke(&id).unwrap();
    let code = host.issue_code(at(3)).unwrap();
    let snapshot = host.snapshot();
    let encoded = snapshot.to_json().to_string();
    for token in [&active, &retired] {
        assert!(!encoded.contains(token.as_str()));
        assert!(encoded.contains(&format!("{:x}", Sha256::digest(token.as_str()))));
    }
    assert!(!encoded.contains(&code));
    let value = serde_json::from_str(&encoded).unwrap();
    let mut decoded = SharingSnapshot::from_json(&value).unwrap();
    assert_eq!(decoded, snapshot);
    let mut restored = SharingManager::restore(decoded.clone()).unwrap();
    assert_eq!(restored.snapshot(), snapshot);
    assert!(restored
        .pair(Network::Tailnet, &code, "new", at(4))
        .is_err());
    let check = |token| restored.execute(Network::Tailnet, token, HostAction::Status, |_| ());
    assert_eq!(check(&active), Ok(()));
    assert_eq!(check(&retired), Err(AccessError::Revoked));
    for bad in ["ff".repeat(33), "+a".repeat(32), "ê".repeat(32)] {
        decoded.devices[0].token_sha256_hex = bad;
        assert!(matches!(
            SharingManager::restore(decoded.clone()),
            Err(AccessError::InvalidSnapshot)
        ));
    }
    decoded.devices[0].token_sha256_hex = decoded.devices[1].token_sha256_hex.clone();
    assert!(SharingManager::restore(decoded).is_err());
}

#[test]
fn fifth_incorrect_attempt_exhausts_the_invitation() {
    let mut host = SharingManager::default();
    host.set_enabled(true);
    let code = host.issue_code(at(0)).unwrap();
    for _ in 0..5 {
        assert!(matches!(
            host.pair(Network::Local, "wrong", "pc", at(1)),
            Err(AccessError::InvalidCode)
        ));
    }
    assert!(matches!(
        host.pair(Network::Local, &code, "pc", at(1)),
        Err(AccessError::InvalidCode)
    ));
}

mod http {
    use super::*;
    use serde_json::{json, Value};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use switcher_remote::{HostTransport, TransportError};

    const CODE: &str = "123456abcdef";
    const TOKEN: &str = "1234567890abcdef1234567890abcdef1234567890abcdef1234567890abcdef";

    fn respond(listener: &TcpListener, route: &str, bearer: &str, response: &str) -> Value {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(at(2))).unwrap();
        let mut reader = BufReader::new(&socket);
        let mut lines = reader.by_ref().lines();
        assert_eq!(lines.next().unwrap().unwrap(), format!("{route} HTTP/1.1"));
        let headers: Vec<_> = lines
            .map(Result::unwrap)
            .take_while(|line| !line.is_empty())
            .collect();
        assert!(headers.contains(&format!("Host: {}", listener.local_addr().unwrap())));
        assert!(headers.contains(&format!("Authorization: Bearer {bearer}")));
        assert!(headers.contains(&"Content-Type: application/json".to_owned()));
        let len = headers
            .iter()
            .find_map(|s| s.strip_prefix("Content-Length: "))
            .unwrap()
            .parse()
            .unwrap();
        let mut body = vec![0; len];
        reader.read_exact(&mut body).unwrap();
        if let Err(e) = socket.write_all(response.as_bytes()) {
            assert!(response.len() > 4 * 1024 * 1024, "{e}");
        }
        if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        }
    }

    fn ok(body: Value) -> String {
        let body = body.to_string();
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    fn pair(listener: &TcpListener) {
        let body = respond(
            listener,
            "POST /api/remote/host/pair",
            CODE,
            &ok(json!({"token":TOKEN})),
        );
        assert_eq!(body, json!({"code":CODE,"name":"work","tailnet":false}));
    }

    #[test]
    fn live_checks_drive_fallback_recovery_and_revocation() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let server = thread::spawn(move || {
            pair(&listener);
            let healthy = ok(json!({"enabled":true}));
            // Simulate an interrupted host by closing without a response.
            for response in [
                &healthy[..],
                "",
                "",
                "",
                &healthy,
                &healthy,
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 2\r\n\r\n{}",
            ] {
                respond(&listener, "GET /api/remote", TOKEN, response);
            }
            let body = respond(
                &listener,
                "POST /api/remote/host-update",
                TOKEN,
                &ok(json!({"installed":true})),
            );
            assert_eq!(body, json!({"confirmed":true}));
        });
        let transport = HostTransport::pair(&address, Network::Local, CODE, "work").unwrap();
        let mut client = Client::connected(WorkingContext {
            directory: "/work".into(),
            tools: vec![],
            settings: Value::Null,
        });
        let mut check = |time| {
            client.health(at(time), transport.health().unwrap_or(false));
            client.mode()
        };
        assert_eq!(check(1), Mode::Host);
        assert_eq!(check(2), Mode::Unreachable { since: at(2) });
        assert_eq!(check(31), Mode::Unreachable { since: at(2) });
        assert_eq!(check(32), Mode::Fallback { successes: 0 });
        assert_eq!(check(33), Mode::Fallback { successes: 1 });
        assert_eq!(check(34), Mode::Host);
        assert_eq!(transport.health(), Err(TransportError::Status(403)));
        assert_eq!(transport.host_update(true).unwrap()["installed"], true);
        server.join().unwrap();
        assert_eq!(transport.health(), Err(TransportError::Unavailable));
    }

    #[test]
    fn rejects_bad_framing_invalid_json_and_oversized_responses() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let responses = [
            "garbage\r\nContent-Length: 2\r\n\r\n{}".to_string(),
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n{}".to_string(),
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}".to_string(),
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 2\r\n\r\n{}"
                .to_string(),
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nxx".to_string(),
            ok(json!({"data":"a".repeat(4 * 1024 * 1024)})),
        ];
        let count = responses.len();
        let server = thread::spawn(move || {
            pair(&listener);
            for response in responses {
                respond(&listener, "GET /api/system/fleet", TOKEN, &response);
            }
        });
        let transport = HostTransport::pair(&address, Network::Local, CODE, "work").unwrap();
        for _ in 0..count {
            assert_eq!(transport.fleet(), Err(TransportError::InvalidResponse));
        }
        server.join().unwrap();
    }

    #[test]
    fn rejects_unauthorized_hosts_and_invalid_bearers_before_connecting() {
        for (addr, network) in [
            ("100.64.0.1:8080", Network::Local),
            ("192.0.2.1:123", Network::Tailnet),
            ("localhost:0", Network::Local),
            ("localhost:1\r\nX:1", Network::Tailnet),
            ("http://127.0.0.1:123", Network::Local),
        ] {
            assert!(matches!(
                HostTransport::pair(addr, network, CODE, "work"),
                Err(TransportError::InvalidAddress)
            ));
        }
        assert!(matches!(
            HostTransport::pair("localhost:123", Network::Local, "bad\r\n", "work"),
            Err(TransportError::InvalidCode)
        ));
    }
}
