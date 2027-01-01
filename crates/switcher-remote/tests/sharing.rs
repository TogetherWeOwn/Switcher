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
