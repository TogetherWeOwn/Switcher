use std::fs;
use switcher_desktop::sync::{Index, Phase, SessionSync};

#[test]
fn interrupted_session_sync_resumes_or_rolls_back_without_duplicate_sessions() {
    let path = std::env::temp_dir().join(format!("desktop-sync-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    let open = || SessionSync::open(&path).unwrap();
    let mut sync = open();
    assert!(SessionSync::open(&path).is_err());
    let first = Index::from([("one".into(), "original".into())]);
    assert!(!sync.prepare(&first, false).unwrap());
    assert_eq!(sync.phase().unwrap(), Phase::Idle);
    assert!(sync.sessions().unwrap().is_empty());
    assert!(sync.prepare(&first, true).unwrap());
    drop(sync);
    let mut sync = open();
    assert_eq!(sync.phase().unwrap(), Phase::Prepared);
    assert!(sync.sessions().unwrap().is_empty());
    assert!(sync.finish().is_err());
    sync.apply().unwrap();
    sync.finish().unwrap();
    assert!(!sync.prepare(&first, true).unwrap());
    let conflict = Index::from([("one".into(), "unrelated".into())]);
    assert!(sync.prepare(&conflict, true).is_err());
    let second = Index::from([("two".into(), "another".into())]);
    assert!(sync.prepare(&second, true).unwrap());
    sync.apply().unwrap();
    drop(sync);
    let mut sync = open();
    assert_eq!(sync.phase().unwrap(), Phase::Applied);
    assert_eq!(sync.sessions().unwrap().len(), 2);
    assert!(!sync.restore(false).unwrap());
    assert!(sync.restore(true).unwrap());
    assert_eq!(sync.sessions().unwrap(), first);
    assert_eq!(sync.phase().unwrap(), Phase::Idle);
    assert!(sync.prepare(&second, true).unwrap());
    sync.apply().unwrap();
    sync.finish().unwrap();
    assert!(sync.restore(true).unwrap());
    drop(sync);
    assert_eq!(open().sessions().unwrap(), first);
    fs::remove_dir_all(path).unwrap();
}
