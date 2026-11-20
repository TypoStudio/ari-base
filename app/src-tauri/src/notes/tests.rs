use super::*;
use crate::runtime::test_ctx::InMemoryRuntimeContext as TestContext;
use crate::runtime::RuntimeContext;

fn with_store(test: impl FnOnce(&Storage)) {
    let ctx = TestContext::new();
    crate::runtime::origins::ensure_origin(&ctx, ORIGIN, crate::runtime::origins::TrustKind::Bundled, "App")
        .expect("origin");
    let storage = ctx.storage().expect("storage");
    test(&storage);
}

fn new(title: &str, body: &str) -> NewNote {
    NewNote { title: title.into(), body: body.into() }
}

fn titles(list: Vec<NoteSummary>) -> Vec<String> {
    list.into_iter().map(|n| n.title).collect()
}

/// Waits out the clock's millisecond so two writes are told apart by time alone.
fn tick() {
    std::thread::sleep(std::time::Duration::from_millis(3));
}

#[test]
fn notes_are_added_read_renamed_edited_and_deleted() {
    with_store(|s| {
        let a = add(s, new("first", "# Body\n\n- one\n")).expect("a");
        assert!(a.id.starts_with("note_") && !a.pinned);
        assert_eq!(get(s, &a.id).expect("get"), Some(a.clone()));
        tick();
        let renamed = update(s, &a.id, NotePatch { title: Some("renamed".into()), ..Default::default() }).expect("rename");
        assert_eq!((renamed.title.as_str(), renamed.body.as_str()), ("renamed", "# Body\n\n- one\n"));
        assert!(renamed.updated_at > a.updated_at && renamed.created_at == a.created_at);
        let edited = update(s, &a.id, NotePatch { body: Some("new".into()), ..Default::default() }).expect("edit");
        assert_eq!(get(s, &a.id).expect("get").expect("there").body, "new");
        assert!(edited.updated_at > renamed.updated_at);
        assert!(delete(s, &a.id).expect("delete"));
        assert!(!delete(s, &a.id).expect("again"));
        assert_eq!(get(s, &a.id).expect("get"), None);
        assert_eq!(update(s, &a.id, NotePatch::default()).unwrap_err(), NoteError::NotFound);
    });
}

/// Pinned first, then by last edit; pinning does not count as an edit.
#[test]
fn the_list_is_pinned_first_then_by_last_edit() {
    with_store(|s| {
        let a = add(s, new("a", "")).expect("a");
        tick();
        let b = add(s, new("b", "")).expect("b");
        tick();
        let c = add(s, new("c", "")).expect("c");
        assert_eq!(titles(list(s, None, None).expect("list")), ["c", "b", "a"]);
        tick();
        update(s, &a.id, NotePatch { body: Some("touched".into()), ..Default::default() }).expect("edit a");
        assert_eq!(titles(list(s, None, None).expect("list")), ["a", "c", "b"]);
        let pinned = update(s, &b.id, NotePatch { pinned: Some(true), ..Default::default() }).expect("pin b");
        assert!(pinned.pinned);
        assert_eq!(pinned.updated_at, b.updated_at, "a pin is not an edit");
        assert_eq!(titles(list(s, None, None).expect("list")), ["b", "a", "c"]);
        tick();
        update(s, &c.id, NotePatch { title: Some("c2".into()), ..Default::default() }).expect("edit c");
        assert_eq!(titles(list(s, None, None).expect("list")), ["b", "c2", "a"], "a pinned note stays first");
        update(s, &b.id, NotePatch { pinned: Some(false), ..Default::default() }).expect("unpin");
        assert_eq!(titles(list(s, None, None).expect("list")), ["c2", "a", "b"]);
        assert_eq!(list(s, None, Some(1)).expect("limit").len(), 1);
        // Saving what is already there is not an edit either.
        let same = update(s, &a.id, NotePatch { title: Some("a".into()), body: Some("touched".into()), ..Default::default() }).expect("same");
        assert_eq!(titles(list(s, None, None).expect("list"))[1], "a");
        assert_eq!(same.updated_at, get(s, &a.id).unwrap().unwrap().updated_at);
    });
}

#[test]
fn search_matches_every_word_in_the_title_or_body_in_any_case() {
    with_store(|s| {
        add(s, new("Groceries", "Milk, eggs and **Bread**")).expect("1");
        add(s, new("회의 메모", "다음 주 발표 자료를 정리한다.\n\n- [ ] 슬라이드")).expect("2");
        add(s, new("Trip", "Book the train to Busan")).expect("3");
        let find = |q: &str| {
            let mut found = titles(list(s, Some(q), None).expect("search"));
            found.sort();
            found
        };
        assert_eq!(find("bread"), ["Groceries"], "case, and a match only in the body");
        assert_eq!(find("GROCERIES"), ["Groceries"]);
        assert_eq!(find("발표"), ["회의 메모"], "Korean, in the body");
        assert_eq!(find("회의"), ["회의 메모"], "Korean, in the title");
        assert_eq!(find("슬라이드 정리"), ["회의 메모"], "every word, anywhere");
        assert_eq!(find("train milk"), Vec::<String>::new(), "words in different notes do not match");
        assert_eq!(find("busan"), ["Trip"]);
        assert_eq!(find("nothing-like-this"), Vec::<String>::new());
        assert_eq!(find("   ").len(), 3, "a blank query is the whole list");
        assert_eq!(list(s, Some(&"q".repeat(QUERY_MAX + 1)), None).unwrap_err().code(), "invalid_note");
    });
}

#[test]
fn a_list_row_carries_a_plain_excerpt_not_the_body() {
    with_store(|s| {
        add(s, new("t", "# Heading\n\n- [x] **first** _item_\n> quoted `code`\n```rust\nfn x() {}\n```\n| a | b |\n\nSee [the manual](https://example.com) and ![a cat](cat.png).\n")).expect("add");
        let row = list(s, None, None).expect("list").remove(0);
        assert_eq!(row.excerpt, "Heading first item quoted code fn x() {} See the manual and a cat.");
        add(s, new("long", &"가".repeat(500))).expect("long");
        let row = list(s, Some("long"), None).expect("list").remove(0);
        assert_eq!(row.excerpt.chars().count(), EXCERPT_CHARS + 1);
        assert!(row.excerpt.ends_with('…'));
        assert!(serde_json::to_value(&row).unwrap().get("body").is_none());
    });
}

#[test]
fn the_field_rules_hold_for_add_and_update() {
    with_store(|s| {
        for bad in [new("", ""), new("  ", ""), new(&"x".repeat(TITLE_MAX + 1), ""), new("t", &"b".repeat(BODY_MAX + 1))] {
            assert_eq!(add(s, bad.clone()).map(|_| ()).unwrap_err().code(), "invalid_note", "{bad:?}");
        }
        assert!(add(s, new(&"한".repeat(TITLE_MAX), &"글".repeat(BODY_MAX))).is_ok(), "characters, not bytes");
        let a = add(s, new("a", "")).expect("a");
        for patch in [
            NotePatch { title: Some(" ".into()), ..Default::default() },
            NotePatch { body: Some("b".repeat(BODY_MAX + 1)), ..Default::default() },
        ] {
            assert_eq!(update(s, &a.id, patch).unwrap_err().code(), "invalid_note");
        }
        assert_eq!(get(s, &a.id).unwrap().unwrap().title, "a", "a refused change changes nothing");
    });
}

/// The body is stored as the user wrote it: no trimming, no line-ending or Unicode rewriting.
#[test]
fn the_markdown_body_is_kept_byte_for_byte() {
    with_store(|s| {
        let body = "# 제목\r\n\r\n- [ ] 할 일  \n\t* nested\n\n| a | b |\n|:--|--:|\n| 1 | 2 |\n\n```ts\nconst x = 1\n```\n\u{1F600} e\u{301}\n\n\n";
        let a = add(s, new("t", body)).expect("add");
        assert_eq!(get(s, &a.id).unwrap().unwrap().body, body);
        update(s, &a.id, NotePatch { title: Some("t2".into()), ..Default::default() }).expect("rename");
        assert_eq!(get(s, &a.id).unwrap().unwrap().body, body);
    });
}

/// A note sealed by the earlier sample, with its summary and tags, still opens; its next save
/// writes the title and body alone.
#[test]
fn a_note_sealed_with_the_earlier_summary_and_tags_still_opens() {
    with_store(|s| {
        let old = serde_json::json!({ "title": "old", "body": "text", "summary": "SUMMARY-MARK", "tags": ["x"] });
        let blob = s.encrypt_blob(TABLE, COLUMN, &[ORIGIN, "note_0000000000000001"], old.to_string().as_bytes()).expect("seal");
        s.conn()
            .execute(
                "INSERT INTO notes (origin, id, created_at_ms, updated_at_ms, note_blob) VALUES (?1, 'note_0000000000000001', 1, 1, ?2)",
                rusqlite::params![ORIGIN, blob],
            )
            .expect("insert");
        let note = get(s, "note_0000000000000001").unwrap().unwrap();
        assert_eq!((note.title.as_str(), note.body.as_str(), note.pinned), ("old", "text", false));
        update(s, &note.id, NotePatch { body: Some("new".into()), ..Default::default() }).expect("save");
        let blob: Vec<u8> = s.conn().query_row("SELECT note_blob FROM notes", [], |r| r.get(0)).expect("blob");
        let plain = s.decrypt_blob(TABLE, COLUMN, &[ORIGIN, &note.id], &blob).expect("open");
        assert!(!String::from_utf8(plain).unwrap().contains("SUMMARY-MARK"));
    });
}

/// The user's text is sealed at rest and nowhere else in the clear: after notes are written,
/// edited, searched and one deleted, no file under the data directory — the database, its WAL and
/// shared-memory files included — holds any of the markers, as text or as JSON-escaped text.
#[test]
fn a_notes_text_is_never_in_the_clear_under_the_data_directory() {
    let ctx = TestContext::new();
    crate::runtime::origins::ensure_origin(&ctx, ORIGIN, crate::runtime::origins::TrustKind::Bundled, "App")
        .expect("origin");
    let markers = ["TITLE-7f3c1a9e", "BODY-2b8d4e6f", "EDIT-9a1c3e5b", "SEARCH-4d6f8a0c", "GONE-1e3a5c7d"];
    {
        let s = ctx.storage().expect("storage");
        let kept = add(&s, new(&format!("{} 메모", markers[0]), markers[1])).expect("add");
        update(&s, &kept.id, NotePatch { body: Some(format!("{} {}", markers[1], markers[2])), pinned: Some(true), ..Default::default() }).expect("edit");
        assert!(list(&s, Some(markers[3]), None).expect("search").is_empty());
        let gone = add(&s, new(markers[4], "")).expect("add");
        assert!(delete(&s, &gone.id).expect("delete"));
        assert!(list(&s, None, None).expect("list")[0].excerpt.contains(markers[2]), "it reads back");
    }
    let mut files = Vec::new();
    let mut dirs = vec![ctx.dir().to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() { dirs.push(path) } else { files.push(path) }
        }
    }
    assert!(files.iter().any(|f| f.file_name().is_some_and(|n| n == crate::storage::db::DB_FILE_NAME)), "{files:?}");
    for file in &files {
        let bytes = std::fs::read(file).expect("read");
        for marker in markers {
            assert!(!bytes.windows(marker.len()).any(|w| w == marker.as_bytes()), "{marker} in {}", file.display());
        }
    }
}

/// A sealed note copied onto another row does not open: the id is in the associated data.
#[test]
fn a_note_blob_moved_to_another_id_does_not_open() {
    with_store(|s| {
        let a = add(s, new("a", "")).expect("a");
        let b = add(s, new("b", "")).expect("b");
        s.conn()
            .execute(
                "UPDATE notes SET note_blob = (SELECT note_blob FROM notes WHERE id = ?1) WHERE id = ?2",
                rusqlite::params![a.id, b.id],
            )
            .expect("swap");
        assert_eq!(get(s, &b.id).unwrap_err().code(), "unavailable");
    });
}

/// Every tool's schema is inside the gate's subset, so each is offered and its arguments checked.
#[test]
fn every_tool_schema_loads() {
    for tool in tools::tools() {
        let schema = (tool.input_schema)();
        assert!(
            crate::runtime::toolhost::ToolSpec::admit(tool.name, tool.description, &schema, tool.write).is_ok(),
            "{}",
            tool.name
        );
    }
    let names: Vec<(&str, bool)> = tools::tools().iter().map(|t| (t.name, t.write)).collect();
    assert_eq!(
        names,
        [("list_notes", false), ("search_notes", false), ("read_note", false), ("add_note", true), ("update_note", true)]
    );
}

const CHAT: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";

/// The screen keeps the id of the note's chat with the note: sealed with the text, unchanged by an
/// edit, a pin or a rename, and not an edit itself.
#[test]
fn a_note_keeps_the_id_of_its_chat() {
    with_store(|s| {
        let a = add(s, new("first", "body")).expect("a");
        assert_eq!(a.chat_id, None);
        assert!(!serde_json::to_string(&a).unwrap().contains("chatId"), "absent while there is none");
        tick();
        let set = set_chat(s, &a.id, CHAT).expect("set");
        assert_eq!(set.chat_id.as_deref(), Some(CHAT));
        assert_eq!(set.updated_at, a.updated_at, "not an edit");
        assert_eq!((set.title.as_str(), set.body.as_str(), set.pinned), ("first", "body", false));
        assert_eq!(get(s, &a.id).unwrap(), Some(set.clone()));
        assert_eq!(serde_json::to_value(&set).unwrap()["chatId"], CHAT);
        // Edits and pins carry it along.
        let edited = update(s, &a.id, NotePatch { body: Some("new".into()), pinned: Some(true), ..Default::default() }).expect("edit");
        assert_eq!(edited.chat_id.as_deref(), Some(CHAT));
        assert_eq!(get(s, &a.id).unwrap().unwrap().chat_id.as_deref(), Some(CHAT));
        assert_eq!(all(s).unwrap()[0].chat_id.as_deref(), Some(CHAT));
        // The first id stays: another window's later one is answered the note as it is.
        let other = "conv_aaaaaaaaaaaaaaaaaaaaaa";
        assert_eq!(set_chat(s, &a.id, other).unwrap().chat_id.as_deref(), Some(CHAT));
        assert_eq!(get(s, &a.id).unwrap().unwrap().chat_id.as_deref(), Some(CHAT));
        assert_eq!(get(s, &a.id).unwrap().unwrap().body, "new");
        // The id is sealed with the text, not in the clear.
        let blob: Vec<u8> = s.conn().query_row("SELECT note_blob FROM notes", [], |r| r.get(0)).unwrap();
        assert!(!blob.windows(other.len()).any(|w| w == other.as_bytes()));
        // A summary does not carry it, and a patch cannot.
        assert_eq!(serde_json::to_value(summary(get(s, &a.id).unwrap().unwrap())).unwrap().get("chatId"), None);
        assert!(serde_json::from_value::<NotePatch>(serde_json::json!({ "chatId": CHAT })).is_err());
        assert!(serde_json::from_value::<NewNote>(serde_json::json!({ "title": "t", "chatId": CHAT })).is_err());
    });
}

/// The screen starts a note's conversation over on purpose: the new id takes the place of the first,
/// still not as an edit, and the same rules hold for it.
#[test]
fn a_note_s_chat_is_replaced_only_when_the_screen_says_so() {
    with_store(|s| {
        let a = add(s, new("first", "body")).expect("a");
        // A note without one is given it, as by set_chat.
        assert_eq!(replace_chat(s, &a.id, CHAT).unwrap().chat_id.as_deref(), Some(CHAT));
        tick();
        let other = "conv_aaaaaaaaaaaaaaaaaaaaaa";
        let replaced = replace_chat(s, &a.id, other).expect("replace");
        assert_eq!(replaced.chat_id.as_deref(), Some(other));
        assert_eq!(replaced.updated_at, a.updated_at, "not an edit");
        assert_eq!((replaced.title.as_str(), replaced.body.as_str()), ("first", "body"));
        assert_eq!(get(s, &a.id).unwrap().unwrap().chat_id.as_deref(), Some(other));
        // Without the word, the id stays.
        assert_eq!(set_chat(s, &a.id, CHAT).unwrap().chat_id.as_deref(), Some(other));
        assert!(matches!(replace_chat(s, &a.id, "cmd_eBDSuDrJ2V6vMAmsykyHJg"), Err(NoteError::Invalid(_))));
        assert_eq!(get(s, &a.id).unwrap().unwrap().chat_id.as_deref(), Some(other));
        assert_eq!(replace_chat(s, "note_0000000000000000", CHAT).unwrap_err(), NoteError::NotFound);
    });
}

#[test]
fn only_a_conversation_id_is_kept_and_only_for_a_note_that_exists() {
    with_store(|s| {
        let a = add(s, new("first", "")).expect("a");
        for bad in ["", "conv_", "cmd_eBDSuDrJ2V6vMAmsykyHJg", "note_0123456789abcdef", "conv_a b", "conv_eBDSuDrJ2V6vMAmsykyHJg\n"] {
            assert!(matches!(set_chat(s, &a.id, bad), Err(NoteError::Invalid(_))), "{bad:?}");
        }
        assert_eq!(get(s, &a.id).unwrap().unwrap().chat_id, None);
        assert_eq!(set_chat(s, "note_0000000000000000", CHAT).unwrap_err(), NoteError::NotFound);
    });
}

/// A note sealed before there was a chat id opens without one.
#[test]
fn a_note_sealed_without_a_chat_id_opens_without_one() {
    with_store(|s| {
        let old = serde_json::json!({ "title": "old", "body": "text" });
        let blob = s.encrypt_blob(TABLE, COLUMN, &[ORIGIN, "note_0000000000000002"], old.to_string().as_bytes()).expect("seal");
        s.conn()
            .execute(
                "INSERT INTO notes (origin, id, created_at_ms, updated_at_ms, note_blob) VALUES (?1, 'note_0000000000000002', 1, 1, ?2)",
                rusqlite::params![ORIGIN, blob],
            )
            .expect("insert");
        assert_eq!(get(s, "note_0000000000000002").unwrap().unwrap().chat_id, None);
        assert_eq!(set_chat(s, "note_0000000000000002", CHAT).unwrap().chat_id.as_deref(), Some(CHAT));
    });
}

/// The memo app's tools behind the base's tool gate, as a conversation of the app's own page meets
/// them.
mod behind_the_gate {
    use std::sync::Arc;
    use std::time::Duration;

    use serde_json::json;

    use crate::notes::tools;
    use super::TestContext;
    use crate::runtime::cancel::Cancel;
    use crate::runtime::origins::BUNDLED_ORIGIN;
    use crate::runtime::protocol::Decision;
    use crate::runtime::toolhost::gate::fixture::fixture;
    use crate::runtime::toolhost::ToolHost;
    use crate::runtime::RuntimeContext;

    /// Rule 1 for the tools that live in the app (r9), with the memo app's own tools behind the base's
    /// tool gate (`runtime::toolhost::gate`): the in-app host gets no shortcut. `add_note` and `update_note` wait for their prompt with
    /// nothing written; a no writes nothing; a yes writes what was asked for and tells the memo
    /// window; `list_notes`, `search_notes` and `read_note` ask nobody; and what the notes'
    /// own rules refuse, a tool cannot do either.
    #[tokio::test]
    async fn an_in_app_write_tool_is_held_for_approval_like_any_other() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static TOLD: AtomicUsize = AtomicUsize::new(0);
        crate::notes::on_change(|| {
            TOLD.fetch_add(1, Ordering::SeqCst);
        });
        let f = fixture(BUNDLED_ORIGIN, "default");
        let app = crate::runtime::toolhost::app::AppToolHost::new(f.ctx.storage_slot(), tools::tools());
        f.ctx.set_tool_host(BUNDLED_ORIGIN, Some(app as Arc<dyn ToolHost>));
        let notes = |ctx: &TestContext| crate::notes::list(&ctx.storage().expect("store"), None, None).expect("list");
        let told = TOLD.load(Ordering::SeqCst);

        let call = f.call(BUNDLED_ORIGIN, "add_note", json!({ "title": "kept" }), Cancel::new());
        let record = f.prompt(BUNDLED_ORIGIN).await;
        assert_eq!(record.tool_name, "add_note");
        assert!(record.change.is_none(), "no body: the title in the arguments says it all");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(notes(&f.ctx).is_empty(), "nothing is written while the prompt is open");
        assert_eq!(f.respond(BUNDLED_ORIGIN, &record, &record.request_hash, Decision::Deny).await, Ok(true));
        assert!(!call.await.unwrap().ok);
        assert!(notes(&f.ctx).is_empty(), "a no writes nothing");
        assert_eq!(TOLD.load(Ordering::SeqCst), told, "and tells nobody");

        let call = f.call(BUNDLED_ORIGIN, "add_note", json!({ "title": "kept", "body": "# 회의\n\n- [ ] 자료" }), Cancel::new());
        let record = f.prompt(BUNDLED_ORIGIN).await;
        // S-48: the prompt shows the whole new body under the note's title, not an argument's start.
        assert_eq!(
            serde_json::to_value(record.change.as_ref().expect("a change")).unwrap(),
            json!({ "tool": "write", "path": "kept", "newText": "# 회의\n\n- [ ] 자료" })
        );
        assert_eq!(f.respond(BUNDLED_ORIGIN, &record, &record.request_hash, Decision::Allow).await, Ok(true));
        let outcome = call.await.unwrap();
        assert!(outcome.ok, "{}", outcome.text);
        assert_eq!(notes(&f.ctx).iter().map(|n| n.title.as_str()).collect::<Vec<_>>(), ["kept"]);
        assert!(TOLD.load(Ordering::SeqCst) > told, "a yes tells the memo window");
        let id = notes(&f.ctx)[0].id.clone();
        // The screen keeps a chat id with the note; the agent is never shown it.
        const CHAT: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";
        crate::notes::set_chat(&f.ctx.storage().expect("store"), &id, CHAT).expect("chat id");

        // Reads ask nobody.
        let listed = f.call_now(BUNDLED_ORIGIN, "list_notes", json!({})).await;
        assert!(listed.ok && listed.text.contains("kept"), "{}", listed.text);
        let found = f.call_now(BUNDLED_ORIGIN, "search_notes", json!({ "query": "자료" })).await;
        assert!(found.ok && found.text.contains(&id), "{}", found.text);
        let read = f.call_now(BUNDLED_ORIGIN, "read_note", json!({ "id": id })).await;
        assert!(read.ok && read.text.contains("- [ ] 자료"), "{}", read.text);
        for seen in [&listed, &found, &read] {
            assert!(!seen.text.contains(CHAT) && !seen.text.contains("chatId"), "{}", seen.text);
        }
        let missing = f.call_now(BUNDLED_ORIGIN, "read_note", json!({ "id": "note_0000000000000000" })).await;
        assert!(!missing.ok, "{}", missing.text);
        assert!(f.pending(BUNDLED_ORIGIN).is_empty(), "a read asks nobody");

        // An edit is held too; what the notes' rules refuse is refused after the yes as well.
        let call = f.call(BUNDLED_ORIGIN, "update_note", json!({ "id": id, "title": " " }), Cancel::new());
        let record = f.prompt(BUNDLED_ORIGIN).await;
        assert_eq!(record.tool_name, "update_note");
        f.respond(BUNDLED_ORIGIN, &record, &record.request_hash, Decision::Allow).await.unwrap();
        assert!(!call.await.unwrap().ok, "a blank title");
        let call = f.call(BUNDLED_ORIGIN, "update_note", json!({ "id": id, "body": "new body", "pinned": true }), Cancel::new());
        let record = f.prompt(BUNDLED_ORIGIN).await;
        // The whole body now beside the whole body it would have: `update_note` replaces it.
        assert_eq!(
            serde_json::to_value(record.change.as_ref().expect("a change")).unwrap(),
            json!({ "tool": "edit", "path": "kept", "oldText": "# 회의\n\n- [ ] 자료", "newText": "new body" })
        );
        f.respond(BUNDLED_ORIGIN, &record, &record.request_hash, Decision::Allow).await.unwrap();
        let outcome = call.await.unwrap();
        assert!(outcome.ok && !outcome.text.contains(CHAT) && !outcome.text.contains("chatId"), "{}", outcome.text);
        let note = crate::notes::get(&f.ctx.storage().expect("store"), &id).unwrap().unwrap();
        assert_eq!((note.title.as_str(), note.body.as_str(), note.pinned), ("kept", "new body", true));
        assert_eq!(note.chat_id.as_deref(), Some(CHAT), "an edit by the agent keeps the screen's chat id");
        // Past the schema nothing is asked: too long a body, an unknown field, no delete tool.
        for (tool, args) in [
            ("update_note", json!({ "id": id, "body": "b".repeat(crate::notes::BODY_MAX + 1) })),
            ("update_note", json!({ "id": id, "summary": "x" })),
            ("update_note", json!({ "id": id, "chatId": "conv_aaaaaaaaaaaaaaaaaaaaaa" })),
            ("add_note", json!({ "title": "t", "chatId": CHAT })),
            ("delete_note", json!({ "id": id })),
        ] {
            assert!(!f.call_now(BUNDLED_ORIGIN, tool, args).await.ok, "{tool}");
        }
        assert!(f.pending(BUNDLED_ORIGIN).is_empty());
        assert_eq!(notes(&f.ctx).len(), 1);
    }
}
