//! Tests for the redb KV driver.

use lacrymira::*;
use lacrymira_redb::RedbStore;

fn store() -> RedbStore {
    RedbStore::open_in_memory().expect("open in-memory store")
}

#[test]
fn set_get_round_trip() {
    let s = store();
    let set = Command::Kv {
        namespace: "test".into(),
        op: KvOp::Set {
            key: Value::Text("hello".into()),
            value: Value::Text("world".into()),
        },
    };
    s.execute(&set).unwrap();

    let get = Command::Kv {
        namespace: "test".into(),
        op: KvOp::Get {
            key: Value::Text("hello".into()),
        },
    };
    match s.execute(&get).unwrap() {
        Reply::Value(Some(Value::Text(v))) => assert_eq!(v, "world"),
        other => panic!("expected Value(Some(Text)), got {:?}", other),
    }
}

#[test]
fn get_missing_returns_none() {
    let s = store();
    let cmd = Command::Kv {
        namespace: "test".into(),
        op: KvOp::Get {
            key: Value::Text("nope".into()),
        },
    };
    assert_eq!(s.execute(&cmd).unwrap(), Reply::Value(None));
}

#[test]
fn delete_removes_entry() {
    let s = store();
    let key = Value::Text("k".into());
    s.execute(&Command::Kv {
        namespace: "ns".into(),
        op: KvOp::Set {
            key: key.clone(),
            value: Value::I64(42),
        },
    })
    .unwrap();

    let del = Command::Kv {
        namespace: "ns".into(),
        op: KvOp::Delete { key: key.clone() },
    };
    assert_eq!(s.execute(&del).unwrap(), Reply::Affected(1));
    // Second delete affects 0
    assert_eq!(s.execute(&del).unwrap(), Reply::Affected(0));
}

#[test]
fn namespaces_are_isolated() {
    let s = store();
    let key = Value::Text("shared-key".into());
    s.execute(&Command::Kv {
        namespace: "ns1".into(),
        op: KvOp::Set {
            key: key.clone(),
            value: Value::Text("from-ns1".into()),
        },
    })
    .unwrap();
    s.execute(&Command::Kv {
        namespace: "ns2".into(),
        op: KvOp::Set {
            key: key.clone(),
            value: Value::Text("from-ns2".into()),
        },
    })
    .unwrap();

    let r1 = s
        .execute(&Command::Kv {
            namespace: "ns1".into(),
            op: KvOp::Get { key: key.clone() },
        })
        .unwrap();
    let r2 = s
        .execute(&Command::Kv {
            namespace: "ns2".into(),
            op: KvOp::Get { key },
        })
        .unwrap();
    assert_eq!(r1, Reply::Value(Some(Value::Text("from-ns1".into()))));
    assert_eq!(r2, Reply::Value(Some(Value::Text("from-ns2".into()))));
}

#[test]
fn scan_returns_range() {
    let s = store();
    for i in 0..5 {
        s.execute(&Command::Kv {
            namespace: "scan".into(),
            op: KvOp::Set {
                key: Value::Text(format!("key-{}", i)),
                value: Value::I64(i as i64),
            },
        })
        .unwrap();
    }
    let scan = Command::Kv {
        namespace: "scan".into(),
        op: KvOp::Scan {
            start: None,
            end: None,
            limit: Some(3),
        },
    };
    match s.execute(&scan).unwrap() {
        Reply::Entries(entries) => assert_eq!(entries.len(), 3),
        other => panic!("expected Entries, got {:?}", other),
    }
}

#[test]
fn all_value_types_round_trip() {
    let s = store();
    let values = vec![
        Value::Null,
        Value::Bool(true),
        Value::I32(-42),
        Value::I64(i64::MAX),
        Value::F64(3.15),
        Value::Text("unicode: 你好 🌍".into()),
        Value::Bytes(vec![0, 255, 128]),
        Value::Uuid("01234567-89ab-cdef-0123-456789abcdef".into()),
        Value::Timestamp("2026-11-21T15:30:00Z".into()),
        Value::Json("{\"a\":[1,2]}".into()),
    ];
    for (i, v) in values.iter().enumerate() {
        let key = Value::Text(format!("val-{}", i));
        s.execute(&Command::Kv {
            namespace: "types".into(),
            op: KvOp::Set {
                key,
                value: v.clone(),
            },
        })
        .unwrap();
    }
    for (i, expected) in values.iter().enumerate() {
        let get = Command::Kv {
            namespace: "types".into(),
            op: KvOp::Get {
                key: Value::Text(format!("val-{}", i)),
            },
        };
        match s.execute(&get).unwrap() {
            Reply::Value(Some(actual)) => assert_eq!(&actual, expected, "type #{}", i),
            other => panic!("type #{}: got {:?}", i, other),
        }
    }
}

#[test]
fn non_kv_command_rejected() {
    let s = store();
    let cmd = Command::Select {
        table: "t".into(),
        filter: None,
        order_by: vec![],
        limit: None,
        offset: None,
        lock: None,
        distinct: false,
    };
    assert!(s.execute(&cmd).is_err());
}

/// A scan must stay inside its namespace even when the database holds rows
/// under other namespaces. The existing isolation test only exercises `Get`,
/// and the existing scan test only ever scans a single-namespace database, so
/// neither reaches this: the old scan had no upper bound and sliced a fixed
/// `ns.len() + 1` bytes off every row it walked, so a row from a shorter
/// namespace was sliced past its end and one from a longer namespace was
/// decoded from the wrong offset.
///
/// MUT: scan-unbounded (walking from the start with no namespace end reaches
/// the foreign rows); MUT: strip-without-check (slicing the prefix off without
/// confirming it is ours).
#[test]
fn scan_stays_inside_its_namespace_in_a_shared_database() {
    let s = store();
    let put = |namespace: &str, key: &str, value: &str| {
        s.execute(&Command::Kv {
            namespace: namespace.into(),
            op: KvOp::Set {
                key: Value::Text(key.into()),
                value: Value::Text(value.into()),
            },
        })
        .expect("set");
    };

    // A shorter namespace sorts before ours; its key bytes are fewer than the
    // prefix the old scan stripped, which is what panicked.
    put("other", "their-key", "from-other");
    put("kotama.annotations", "a", "ours-a");
    put("kotama.annotations", "b", "ours-b");
    // A longer namespace that extends ours sorts after it; without an upper
    // bound the old scan walked into it and decoded from the wrong offset.
    put("kotama.annotationsX", "c", "from-longer");

    let scan = |namespace: &str| {
        s.execute(&Command::Kv {
            namespace: namespace.into(),
            op: KvOp::Scan {
                start: None,
                end: None,
                limit: None,
            },
        })
        .expect("scan")
    };

    match scan("kotama.annotations") {
        Reply::Entries(entries) => {
            let keys: Vec<&str> = entries
                .iter()
                .map(|(k, _)| match k {
                    Value::Text(text) => text.as_str(),
                    other => panic!("expected a text key, got {other:?}"),
                })
                .collect();
            assert_eq!(keys, vec!["a", "b"], "only this namespace's rows");
        }
        other => panic!("expected Entries, got {other:?}"),
    }

    // The shorter namespace is scanned on its own terms too.
    match scan("other") {
        Reply::Entries(entries) => assert_eq!(entries.len(), 1),
        other => panic!("expected Entries, got {other:?}"),
    }

    // Count goes through the same path and must agree with scan.
    let count = s
        .execute(&Command::Kv {
            namespace: "kotama.annotations".into(),
            op: KvOp::Count {
                start: None,
                end: None,
            },
        })
        .expect("count");
    assert_eq!(count, Reply::Affected(2));
}

/// A caller's bounds still apply on top of the namespace: a `start` past the
/// last of this namespace's rows yields nothing rather than reaching into the
/// next namespace, and an `end` inside it cuts the scan short.
#[test]
fn scan_bounds_intersect_with_the_namespace() {
    let s = store();
    for key in ["a", "b", "c"] {
        s.execute(&Command::Kv {
            namespace: "ns".into(),
            op: KvOp::Set {
                key: Value::Text(key.into()),
                value: Value::I64(1),
            },
        })
        .unwrap();
    }
    s.execute(&Command::Kv {
        namespace: "nsX".into(),
        op: KvOp::Set {
            key: Value::Text("z".into()),
            value: Value::I64(1),
        },
    })
    .unwrap();

    let keys_of = |start: Option<&str>, end: Option<&str>| {
        s.execute(&Command::Kv {
            namespace: "ns".into(),
            op: KvOp::Scan {
                start: start.map(|s| Value::Text(s.into())),
                end: end.map(|s| Value::Text(s.into())),
                limit: None,
            },
        })
        .expect("scan")
    };

    // Starting after the last of our rows must not return the next namespace's.
    match keys_of(Some("d"), None) {
        Reply::Entries(entries) => assert!(entries.is_empty(), "got {entries:?}"),
        other => panic!("expected Entries, got {other:?}"),
    }
    // An end inside our namespace cuts the scan short as asked.
    match keys_of(None, Some("b")) {
        Reply::Entries(entries) => assert_eq!(entries.len(), 1),
        other => panic!("expected Entries, got {other:?}"),
    }
}
