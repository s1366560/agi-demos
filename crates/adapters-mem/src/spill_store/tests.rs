use agistack_core::agent::spill::{
    spill_find, spill_if_needed, spill_read, ToolText, MAX_MATCHES, MAX_PAGE_BYTES,
    MAX_PREVIEW_BYTES,
};
use futures::executor::block_on;

use super::*;

#[test]
fn long_utf8_line_has_bounded_preview_and_lossless_read_pages() {
    block_on(async {
        let store = InMemorySpillStorage::default()
            .for_authorized_scope("t", "p", "a")
            .unwrap();
        let data = format!("\u{1F9EA}{}\n末尾\u{1F431}\n", "甲\u{1F642}".repeat(2500));
        let view = spill_if_needed(&store, "s", "blob", &data, 16)
            .await
            .unwrap();
        let ToolText::Spilled {
            head,
            tail,
            total_bytes,
            omitted_bytes,
            ..
        } = view
        else {
            panic!("expected spill");
        };
        assert_eq!(total_bytes, data.len());
        assert!(head.len() + tail.len() <= MAX_PREVIEW_BYTES);
        assert_eq!(head.len() + omitted_bytes + tail.len(), data.len());
        assert!(data.starts_with(&head) && data.ends_with(&tail));
        let mut joined = String::new();
        let mut cursor = 0;
        loop {
            let page = spill_read(&store, "s", "blob", cursor, MAX_PAGE_BYTES - 1, 1)
                .await
                .unwrap();
            assert!(page.text.len() < MAX_PAGE_BYTES);
            assert!(page.text.lines().count() <= 1);
            joined.push_str(&page.text);
            let Some(next) = page.next_byte else { break };
            assert!(next > cursor);
            cursor = next;
        }
        assert_eq!(joined, data);
        assert!(spill_read(&store, "s", "blob", 1, 10, 1).await.is_err());
        assert!(spill_read(&store, "s", "blob", 0, usize::MAX, 1)
            .await
            .is_err());
    });
}

#[test]
fn immutable_blobs_and_each_scope_dimension_are_independent() {
    block_on(async {
        let storage = InMemorySpillStorage::default();
        let original = storage.for_authorized_scope("t", "p", "a").unwrap();
        original.save("s", "shared-id", "original").await.unwrap();
        original.save("s", "shared-id", "original").await.unwrap();
        assert!(original.save("s", "shared-id", "different").await.is_err());
        assert!(original
            .load("other-session", "shared-id")
            .await
            .unwrap()
            .is_none());
        for (t, p, a) in [
            ("other", "p", "a"),
            ("t", "other", "a"),
            ("t", "p", "other"),
        ] {
            let separate = storage.for_authorized_scope(t, p, a).unwrap();
            assert!(separate.load("s", "shared-id").await.unwrap().is_none());
            separate.save("s", "shared-id", "separate").await.unwrap();
        }
        assert_eq!(
            original
                .load("s", "shared-id")
                .await
                .unwrap()
                .unwrap()
                .as_ref(),
            "original"
        );
    });
}

#[test]
fn search_results_and_snippets_are_bounded_and_resume_without_duplicates() {
    block_on(async {
        let store = InMemorySpillStorage::default()
            .for_authorized_scope("t", "p", "a")
            .unwrap();
        let data = "月needle☀".repeat(MAX_MATCHES * 2 + 1);
        store.save("s", "blob", &data).await.unwrap();
        let mut cursor = 0;
        let mut offsets = Vec::new();
        loop {
            let page = spill_find(&store, "s", "blob", cursor, "needle", MAX_MATCHES)
                .await
                .unwrap();
            assert!(page.matches.len() <= MAX_MATCHES);
            assert!(page.matches.iter().all(|hit| hit.snippet.len() <= 256));
            offsets.extend(page.matches.iter().map(|hit| hit.byte_offset));
            let Some(next) = page.next_byte else { break };
            assert!(next > cursor);
            cursor = next;
        }
        assert_eq!(
            offsets,
            data.match_indices("needle")
                .map(|(i, _)| i)
                .collect::<Vec<_>>()
        );
    });
}

#[test]
fn preview_limits_line_count_and_capacity_does_not_evict_existing_blobs() {
    block_on(async {
        let storage = InMemorySpillStorage::default();
        let store = storage.for_authorized_scope("t", "p", "a").unwrap();
        let data = "a\n".repeat(1000);
        let ToolText::Spilled { head, tail, .. } =
            spill_if_needed(&store, "s", "original", &data, 1)
                .await
                .unwrap()
        else {
            panic!("expected spill")
        };
        assert!(head.lines().count() <= 80);
        assert!(tail.lines().count() <= 40);
        for i in 0..MAX_ENTRIES - 1 {
            store.save("s", &format!("blob-{i}"), "").await.unwrap();
        }
        assert!(store.save("s", "new", "").await.is_err());
        assert_eq!(
            store.load("s", "original").await.unwrap().unwrap().as_ref(),
            data
        );
        store.save("s", "original", &data).await.unwrap();
    });
}
