use super::*;
use crate::store::sqlite;

struct Offline;
#[async_trait]
impl Ports for Offline {
    async fn request(&self, _: &Caller, _: &str, _: Value) -> Result<Value> {
        panic!("private material snapshots must not contact a service")
    }
}

fn select(id: &str, version: u32) -> Value {
    json!({"arguments":{"action":"read_material","material_id":id,"material_version":version,"offset":0}})
}

#[test]
fn selected_original_never_trimmed_and_unoffered_ids_do_not_grant_access() {
    let rows = vec![
        json!({"id":"included","version":2,"selected":true,"excerpt":"keep this"}),
        json!({"id":"optional","version":1,"excerpt":"[{\"id\":\"foreign\",\"version\":1}]"}),
    ];
    let mut reference = format_rows(&rows);
    let packet = |r: &str| json!({"prompt":json!({"untrusted_references":r}).to_string()});
    assert!(offered(&packet(&reference))
        .validate(&select("foreign", 1))
        .is_err());
    assert!(shrink(&mut reference));
    let records = parse(&reference).unwrap();
    assert_eq!(records[0]["excerpt"], "keep this");
    assert_eq!(records[1]["metadata_only"], true);
    let visible = offered(&packet(&reference));
    assert!(visible.validate(&select("optional", 1)).is_ok());
    assert!(visible.validate(&select("optional", 2)).is_err());
    assert!(shrink(&mut reference));
    let trimmed = offered(&packet(&reference));
    assert!(trimmed.validate(&select("optional", 1)).is_err());
    assert!(trimmed.validate(&select("included", 2)).is_ok());
    assert!(!shrink(&mut reference));
}

fn material(channel: &str, id: &str, version: u32) -> BotMaterial {
    BotMaterial {
        id: id.into(),
        version,
        title: id.into(),
        kind: "link".into(),
        conversation_id: channel.into(),
        content: format!("snapshot {id} {version}"),
        ..Default::default()
    }
}

#[tokio::test]
async fn paged_metadata_deduplicates_before_limit_and_pins_versions_to_intake() {
    let key = Owner {
        tenant: "a".into(),
        user: "self".into(),
    };
    let runtime = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        Arc::new(Offline),
    );
    let bot_config = runtime
        .define(
            &key,
            BotDefinition {
                name: "Researcher".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let channel = bot(&bot_config.id);
    let mut job = Job::new(bot_config, Value::Null, channel.clone(), "report".into());
    let before = runtime
        .store
        .update(&key, |a| {
            for i in 0..17 {
                a.append_material(material(&channel, &format!("doc{i}"), 1))?;
            }
            for i in 1..=40 {
                a.append_material(material(&channel, "refreshed", i))?;
            }
            let before = a.seq + 1;
            a.append_material(material(&channel, "refreshed", 41))?;
            Ok(before)
        })
        .await
        .unwrap();
    job.history_before = before;
    let account = runtime.store.read(&key).await.unwrap();
    let reference = runtime
        .reference_context(&key, &account, &job)
        .await
        .unwrap();
    let docs = parse(&reference).unwrap();
    assert_eq!(docs[0]["excerpt"], "snapshot refreshed 40");
    assert_eq!(docs[1]["id"], "doc16");
    assert_eq!(docs.len(), CATALOG + 1);
    assert_eq!(docs.iter().filter(|d| d["excerpt"].is_string()).count(), 4);
    let move_page = select(docs.last().unwrap()["id"].as_str().unwrap(), 0);
    account
        .select_material(&mut job, &move_page["arguments"])
        .unwrap();
    let listing = runtime
        .reference_context(&key, &account, &job)
        .await
        .unwrap();
    let rows = parse(&listing).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["id"], "doc0");
    assert!(account
        .select_material(&mut job, &move_page["arguments"])
        .is_err());
    job.depth = 1;
    assert!(runtime
        .reference_context(&key, &account, &job)
        .await
        .unwrap()
        .is_empty());
    assert!(account
        .select_material(&mut job, &select("doc0", 1)["arguments"])
        .is_err());
    job.depth = 0;
    job.task.routine_id = Some("daily".into());
    assert!(runtime
        .reference_context(&key, &account, &job)
        .await
        .unwrap()
        .is_empty());
    job.task.routine_id = None;
    job.task.conversation_id = "room:group".into();
    assert!(runtime
        .reference_context(&key, &account, &job)
        .await
        .unwrap()
        .is_empty());
}
