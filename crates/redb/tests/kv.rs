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
/// `ns.len() + 1` bytes off every row it walked. A shorter foreign namespace
/// panicked (the slice ran past its key), and one sharing our name minus its
/// last byte was decoded from the wrong offset.
///
/// Key order, for the fixture below (`ns ++ 0xFF ++ msgpack(key)`): the row
/// for `kotama.annotationsX` sorts **before** ours because `X` (`0x58`) is
/// below the `0xFF` separator, and `other` sorts **after** ours. Both are
/// outside the namespace's range, on either side of it.
///
/// MUT: scan-unbounded (walking from the start with no namespace end reaches
/// the rows after ours).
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

    put("other", "their-key", "from-other");
    put("kotama.annotationsX", "c", "from-annotations-x");
    put("kotama.annotations", "a", "ours-a");
    put("kotama.annotations", "b", "ours-b");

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

    // The neighbours are scanned on their own terms too.
    assert_eq!(
        scan("other").entries_len(),
        Some(1),
        "a namespace after ours sees only its own row"
    );
    assert_eq!(
        scan("kotama.annotationsX").entries_len(),
        Some(1),
        "a namespace before ours sees only its own row"
    );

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

/// The namespace's upper bound must be the **true** successor of its prefix.
///
/// A namespace whose name is ours with the last byte incremented and more
/// characters after it sorts between our prefix and a bound that kept the
/// `0xFF` separator. With such a loose bound the scan decoded that foreign
/// row from the wrong offset — a decode error at best, a plausible foreign
/// value at worst. The names here are chosen so the bound is what stands
/// between the scan and the foreign row: `ba` begins with `b`, the byte after
/// `a`, and is longer.
///
/// MUT: successor-keeps-separator (incrementing without truncating admits the
/// foreign row: `scan` errors or returns it, and `count` reports two).
#[test]
fn the_namespace_bound_is_the_true_successor() {
    let s = store();
    let put = |namespace: &str, key: &str| {
        s.execute(&Command::Kv {
            namespace: namespace.into(),
            op: KvOp::Set {
                key: Value::Text(key.into()),
                value: Value::I64(1),
            },
        })
        .expect("set");
    };
    put("a", "key");
    put("ba", "key");
    put("ba-longer", "key");

    let scan = s
        .execute(&Command::Kv {
            namespace: "a".into(),
            op: KvOp::Scan {
                start: None,
                end: None,
                limit: None,
            },
        })
        .expect("scan must not reach the foreign rows");
    assert_eq!(scan.entries_len(), Some(1), "only our row");

    let count = s
        .execute(&Command::Kv {
            namespace: "a".into(),
            op: KvOp::Count {
                start: None,
                end: None,
            },
        })
        .expect("count must not reach the foreign rows");
    assert_eq!(count, Reply::Affected(1));
}

/// A caller's bounds still apply on top of the namespace: a `start` past the
/// last of this namespace's rows yields nothing rather than reaching into a
/// namespace that sorts after it, and an `end` inside it cuts the scan short.
///
/// The foreign namespace `o` sorts **after** `ns`, so it is the namespace end,
/// not the lower bound, that keeps it out when `start` is past our rows.
///
/// MUT: no-namespace-end (dropping the upper bound lets a `start` past our
/// rows return `o`'s).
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
        namespace: "o".into(),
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
    assert_eq!(keys_of(None, Some("b")).entries_len(), Some(1));
}

/// The empty namespace is the one case with no upper bound: its prefix is the
/// single byte `0xFF`, which no other namespace's key can start with, since a
/// `&str` never contains `0xFF`. Its scan is still confined to its own rows.
///
/// MUT: empty-namespace-bounded (giving the empty namespace an upper bound
/// anyway — `successor` returning `Some` for `[0xFF]` — drops its rows).
#[test]
fn the_empty_namespace_scans_only_its_own_rows() {
    let s = store();
    for (namespace, key) in [("", "mine-a"), ("", "mine-b"), ("A", "theirs")] {
        s.execute(&Command::Kv {
            namespace: namespace.into(),
            op: KvOp::Set {
                key: Value::Text(key.into()),
                value: Value::I64(1),
            },
        })
        .unwrap();
    }

    let scan = s
        .execute(&Command::Kv {
            namespace: String::new(),
            op: KvOp::Scan {
                start: None,
                end: None,
                limit: None,
            },
        })
        .expect("scan");
    assert_eq!(scan.entries_len(), Some(2));
}

/// Test helper: how many rows a scan reply carries.
trait EntriesLen {
    fn entries_len(&self) -> Option<usize>;
}

impl EntriesLen for Reply {
    fn entries_len(&self) -> Option<usize> {
        match self {
            Reply::Entries(entries) => Some(entries.len()),
            _ => None,
        }
    }
}
