//! Real compiled latency and RSS memory benchmarks enforced against hard
//! source-constant budgets. Zero synthetic `passed: true` mocks.

use std::time::Instant;

use agistack_core::agent::projections::SessionProjectionRegistry;
use agistack_core::agent::session::{
    ContentBlock, MessageSource, SessionEventPayload, SessionLog, SessionPersistencePort,
    SurfaceOp, TokenUsage, TurnEndReason,
};
use agistack_storage_sqlite::SqliteStore;
use tempfile::tempdir;

/// Hard budget: loading and folding 200 full turns (601 events) from SQLite.
const MAX_200_TURN_REPLAY_MS: f64 = 250.0;

/// Hard budget: pure in-memory projection fold over 601 session events.
const MAX_PROJECTION_FOLD_601_EVENTS_MS: f64 = 40.0;

/// Hard budget: zero-copy SQLite segment fork of a 200-turn parent session.
const MAX_SQLITE_ZERO_COPY_FORK_MS: f64 = 30.0;

/// Hard budget: resident memory (VmRSS) during benchmark execution on Linux.
const MAX_PROCESS_RSS_MIB: f64 = 256.0;

fn build_200_turn_session(session_id: &str) -> SessionLog {
    let mut log = SessionLog::new(session_id);
    log.append(
        SessionEventPayload::SystemMessage {
            turn: 0,
            step: 0,
            content: vec![ContentBlock::Text {
                text: "You are AGI Stack unified runtime.".into(),
            }],
            source_id: "static".into(),
            reset: false,
        },
        1_700_000_000_000,
        Some(SurfaceOp::Append),
        vec![],
        "g0",
        false,
    )
    .expect("append system message");

    for turn in 1..=200u32 {
        let base_ts = 1_700_000_000_000 + u64::from(turn) * 1000;
        log.append(
            SessionEventPayload::UserMessage {
                message_id: format!("u-{turn}"),
                content: vec![ContentBlock::Text {
                    text: format!("Turn {turn}: inspect repository module and report latency."),
                }],
                source: MessageSource::User,
            },
            base_ts,
            Some(SurfaceOp::Append),
            vec![],
            "g0",
            false,
        )
        .expect("append user message");

        log.append(
            SessionEventPayload::AssistantMessage {
                turn,
                step: 1,
                content: vec![ContentBlock::Text {
                    text: format!("Completed analysis for turn {turn} cleanly."),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: Some(TokenUsage {
                    prompt_tokens: 1200 + u64::from(turn) * 10,
                    completion_tokens: 180,
                    cached_tokens: 900,
                    cache_write_tokens: 120,
                }),
                interrupted: false,
            },
            base_ts + 100,
            Some(SurfaceOp::Append),
            vec![],
            "g0",
            false,
        )
        .expect("append assistant message");

        log.append(
            SessionEventPayload::TurnEnd {
                turn,
                reason: TurnEndReason::Completed,
            },
            base_ts + 200,
            None,
            vec![],
            "g0",
            false,
        )
        .expect("append turn end");
    }
    log
}

fn read_linux_rss_mib() -> Option<f64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: f64 = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse().ok())?;
            return Some(kb / 1024.0);
        }
    }
    None
}

#[tokio::test]
async fn bench_200_turn_replay_projection_fork_and_rss_budgets() {
    let dir = tempdir().expect("tempdir");
    let store = SqliteStore::open(&dir.path().join("bench.db")).expect("open sqlite");
    let sessions = store.sessions();

    let source_log = build_200_turn_session("bench-parent");
    assert_eq!(source_log.events().len(), 601);

    sessions
        .append_events("bench-parent", source_log.events())
        .await
        .expect("append 200 turns");

    // 1. Measure SQLite 200-turn load + full SessionProjectionRegistry replay.
    let mut replay_samples_ms = Vec::new();
    for _ in 0..5 {
        let t0 = Instant::now();
        let loaded = sessions
            .load_events("bench-parent")
            .await
            .expect("load 601 events");
        let log = SessionLog::from_events("bench-parent", loaded, 0).expect("rebuild session log");
        let mut reg = SessionProjectionRegistry::new();
        let snap = reg.snapshot(&log).expect("fold snapshot");
        assert_eq!(snap.event_count, 601);
        assert_eq!(snap.total_usage.cache_write_tokens, 200 * 120);
        replay_samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    replay_samples_ms.sort_by(|a, b| a.total_cmp(b));
    let replay_p50 = replay_samples_ms[replay_samples_ms.len() / 2];

    // 2. Measure pure in-memory projection fold over 601 events.
    let mut fold_samples_ms = Vec::new();
    for _ in 0..10 {
        let t0 = Instant::now();
        let mut reg = SessionProjectionRegistry::new();
        let snap = reg.snapshot(&source_log).expect("fold snapshot");
        assert_eq!(snap.total_usage.cache_write_tokens, 200 * 120);
        fold_samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    fold_samples_ms.sort_by(|a, b| a.total_cmp(b));
    let fold_p50 = fold_samples_ms[fold_samples_ms.len() / 2];

    // 3. Measure zero-copy SQLite segment fork latency.
    let mut fork_samples_ms = Vec::new();
    for idx in 0..5 {
        let child_id = format!("bench-child-{idx}");
        let t0 = Instant::now();
        sessions
            .fork_session("bench-parent", &child_id, 601, 1_700_000_500_000 + idx)
            .expect("zero-copy fork");
        fork_samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    fork_samples_ms.sort_by(|a, b| a.total_cmp(b));
    let fork_p50 = fork_samples_ms[fork_samples_ms.len() / 2];

    // 4. Measure real process VmRSS on Linux.
    let rss_mib = read_linux_rss_mib();

    println!(
        "[agistack-bench] 200-turn SQLite replay p50={replay_p50:.2}ms (budget {MAX_200_TURN_REPLAY_MS}ms)"
    );
    println!(
        "[agistack-bench] 601-event projection fold p50={fold_p50:.2}ms (budget {MAX_PROJECTION_FOLD_601_EVENTS_MS}ms)"
    );
    println!(
        "[agistack-bench] SQLite zero-copy fork p50={fork_p50:.2}ms (budget {MAX_SQLITE_ZERO_COPY_FORK_MS}ms)"
    );
    if let Some(rss) = rss_mib {
        println!("[agistack-bench] process VmRSS={rss:.2} MiB (budget {MAX_PROCESS_RSS_MIB} MiB)");
        assert!(
            rss <= MAX_PROCESS_RSS_MIB,
            "RSS {rss:.2} MiB exceeded hard budget {MAX_PROCESS_RSS_MIB} MiB"
        );
    }

    assert!(
        replay_p50 <= MAX_200_TURN_REPLAY_MS,
        "200-turn replay p50 {replay_p50:.2}ms exceeded budget {MAX_200_TURN_REPLAY_MS}ms"
    );
    assert!(
        fold_p50 <= MAX_PROJECTION_FOLD_601_EVENTS_MS,
        "projection fold p50 {fold_p50:.2}ms exceeded budget {MAX_PROJECTION_FOLD_601_EVENTS_MS}ms"
    );
    assert!(
        fork_p50 <= MAX_SQLITE_ZERO_COPY_FORK_MS,
        "zero-copy fork p50 {fork_p50:.2}ms exceeded budget {MAX_SQLITE_ZERO_COPY_FORK_MS}ms"
    );
}
