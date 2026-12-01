use claw_probe_core::ledger::{LedgerError, sum_bytes};
use serde_json::{Value, json};

const RESERVED_BYTES: u64 = 774;
const COMPONENTS: [&str; 18] = [
    "/reservations/ordinary/0/bytes",
    "/reservations/ordinary/1/bytes",
    "/reservations/ordinary/2/bytes",
    "/reservations/ordinary/3/bytes",
    "/reservations/ordinary/4/bytes",
    "/reservations/ordinary/5/bytes",
    "/request_tails/request/remaining/memory_bytes",
    "/request_tails/request/remaining/graph_bytes",
    "/request_tails/request/in_flight/recovery/tail/memory_bytes",
    "/request_tails/request/in_flight/recovery/tail/graph_bytes",
    "/request_tails/request/in_flight/recovery/demands/0/bytes",
    "/request_tails/request/in_flight/recovery/demands/1/bytes",
    "/request_tails/request/in_flight/initial/demands/0/bytes",
    "/request_tails/request/in_flight/initial/demands/1/bytes",
    "/request_tails/request/in_flight/initial/demands/2/bytes",
    "/request_tails/request/in_flight/initial/demands/3/bytes",
    "/pending_main_growth/memory",
    "/pending_main_growth/graph",
];

fn accounting_ledger(version: u64) -> Value {
    // Mirror the runtime's persisted accounting fields; layout validation belongs to the runtime.
    json!({
        "version": version,
        "reservations": {
            "ordinary": [
                {"class": "memory_database", "bytes": 11},
                {"class": "graph_database", "bytes": 13},
                {"class": "memory_wal", "bytes": 17},
                {"class": "graph_wal_recovery", "bytes": 19},
                {"class": "backups_and_temporary", "bytes": 23},
                {"class": "logs_and_audit", "bytes": 29}
            ]
        },
        "request_tails": {
            "request": {
                "remaining": {"memory_bytes": 31, "graph_bytes": 37},
                "in_flight": {
                    "recovery": {
                        "tail": {"memory_bytes": 41, "graph_bytes": 43},
                        "demands": [
                            {"class": "memory_database", "bytes": 47},
                            {"class": "graph_database", "bytes": 53}
                        ],
                        "initial": false
                    },
                    "initial": {
                        "tail": {"memory_bytes": 0, "graph_bytes": 0},
                        "demands": [
                            {"class": "memory_wal", "bytes": 59},
                            {"class": "graph_wal", "bytes": 61},
                            {"class": "memory_database", "bytes": 67},
                            {"class": "graph_database", "bytes": 71}
                        ],
                        "initial": true
                    }
                }
            }
        },
        "pending_main_growth": {"memory": 73, "graph": 79},
        "main_growth_baseline": {"memory": 1048576, "graph": 2097152},
        "wal_issued": ["ordinary"],
        "request_wal_owners": {"ordinary": "request"}
    })
}

#[test]
fn runtime_v2_and_v3_charge_each_accounting_component_once() {
    for version in [2, 3] {
        let ledger = accounting_ledger(version);
        let bytes = serde_json::to_vec(&ledger).expect("serialize accounting fixture");
        let outcome = sum_bytes(&bytes, RESERVED_BYTES).expect("exact limit passes");
        assert_eq!(outcome.classes, [198, 216, 148, 160, 23, 29]);
        assert_eq!(outcome.unknown, 0);
        assert_eq!(outcome.total, RESERVED_BYTES);
        assert_eq!(outcome.reservation_entries, 4);
        assert_eq!(outcome.demand_count, 12);
        assert_eq!(
            sum_bytes(&bytes, 0).expect("disabled limit").total,
            RESERVED_BYTES
        );

        for pointer in COMPONENTS {
            let mut increased = ledger.clone();
            let component = increased.pointer_mut(pointer).expect("component exists");
            *component = json!(component.as_u64().expect("integer component") + 1);
            let bytes = serde_json::to_vec(&increased).expect("serialize increased fixture");
            assert!(
                matches!(
                    sum_bytes(&bytes, RESERVED_BYTES),
                    Err(LedgerError::ReservedExceed { total, max })
                        if total == RESERVED_BYTES + 1 && max == RESERVED_BYTES
                ),
                "version {version}: omitted or double-counted {pointer}"
            );
        }
    }
}

#[test]
fn unsupported_or_malformed_ledger_versions_are_rejected() {
    for version in [
        json!(0),
        json!(1),
        json!(4),
        json!("3"),
        json!(true),
        Value::Null,
    ] {
        let mut ledger = accounting_ledger(3);
        ledger["version"] = version.clone();
        let bytes = serde_json::to_vec(&ledger).expect("serialize version fixture");
        let error = sum_bytes(&bytes, 0).expect_err("invalid version must fail");
        assert!(
            matches!(error, LedgerError::VersionMismatch { .. }),
            "{version}: {error}"
        );
        assert_eq!(error.exit_code(), 1);
    }
    let mut ledger = accounting_ledger(3);
    ledger
        .as_object_mut()
        .expect("ledger object")
        .remove("version");
    let bytes = serde_json::to_vec(&ledger).expect("serialize missing version");
    assert!(matches!(
        sum_bytes(&bytes, 0),
        Err(LedgerError::VersionMismatch { .. })
    ));
}

#[test]
fn malformed_accounting_components_fail_closed() {
    for pointer in COMPONENTS {
        for value in [json!(-1), json!(true), json!("1"), json!(0.5), Value::Null] {
            let mut ledger = accounting_ledger(3);
            *ledger.pointer_mut(pointer).expect("component exists") = value.clone();
            let bytes = serde_json::to_vec(&ledger).expect("serialize invalid component");
            let error = sum_bytes(&bytes, 0).expect_err("invalid component must fail");
            assert!(
                matches!(
                    error,
                    LedgerError::DemandBytesInvalid { .. }
                        | LedgerError::TailBytesInvalid { .. }
                        | LedgerError::PendingGrowthInvalid { .. }
                ),
                "{pointer}={value}: {error}"
            );
            assert_eq!(error.exit_code(), 1);
        }
    }
}

#[test]
fn accounting_overflow_is_rejected_before_threshold_comparison() {
    let mut ledger = accounting_ledger(3);
    ledger["reservations"]["ordinary"][0]["bytes"] = json!(u64::MAX);
    let bytes = serde_json::to_vec(&ledger).expect("serialize overflow fixture");
    for limit in [0, u64::MAX] {
        let error = sum_bytes(&bytes, limit).expect_err("overflow must fail");
        assert!(matches!(error, LedgerError::Overflow));
        assert_eq!(error.exit_code(), 1);
    }
}
