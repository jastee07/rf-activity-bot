use super::*;
use crate::repository::JsonRepository;
use serde_json::{Value, json};

fn interaction(name: &str, permissions: u64, options: Value) -> CommandInteraction {
    serde_json::from_value(json!({
        "id":"1000", "application_id":"2000", "guild_id":"123", "channel_id":"3000",
        "token":"offline-test-token", "version":1, "locale":"en-US", "entitlements":[],
        "attachment_size_limit":10_000_000,
        "data":{"id":"4000","name":name,"type":1,"options":options},
        "member":{
            "user":{"id":"1","username":"actor","discriminator":"0","avatar":null},
            "roles":[],"deaf":false,"mute":false,"flags":0,"permissions":permissions.to_string()
        }
    }))
    .unwrap()
}

fn app(directory: &std::path::Path) -> App {
    App {
        guild_id: 123,
        test_channel_id: None,
        repository: Arc::new(JsonRepository::new(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/activity.json"),
        )),
        state: StateStore::open(directory.join("state.json"), 123).unwrap(),
        curve: None,
        watermark_path: directory.join("watermark.json"),
    }
}

#[test]
fn native_member_picker_resolves_user_ids_and_preserves_legacy_selections() {
    let kind: ComponentInteractionDataKind = serde_json::from_value(json!({
        "component_type":5, "values":["42"]
    }))
    .unwrap();
    assert_eq!(selected_member(&kind).unwrap(), "42");
    assert!(selected_member(&ComponentInteractionDataKind::UserSelect { values: vec![] }).is_err());
    assert!(
        selected_member(&ComponentInteractionDataKind::UserSelect {
            values: vec![UserId::new(1), UserId::new(2)]
        })
        .is_err()
    );
    assert!(selected_member(&ComponentInteractionDataKind::Button).is_err());
    assert_eq!(
        selected_member(&ComponentInteractionDataKind::StringSelect {
            values: vec!["search".into()]
        })
        .unwrap(),
        "search"
    );
}

#[test]
fn member_search_uses_full_roster_display_names_and_bounded_dropdowns() {
    let mut members = serde_json::Map::new();
    for index in 1..=30 {
        members.insert(
            index.to_string(),
            json!({
                "displayName":format!("Member {index:02}"), "username":"private-handle",
                "messages":0,"vcHours":0,"womPoints":0,"level":0,"xp":0,
                "messagesByMonth":{},"vcHoursByMonth":{},"womPointsByFile":{}
            }),
        );
    }
    let snapshot = Snapshot::from_json(
        &serde_json::to_vec(&members).unwrap(),
        Utc::now(),
        "test".into(),
    )
    .unwrap();
    let state = BoardState {
        owner: 1,
        metric: Metric::Messages,
        period: Period::AllTime,
        page: 0,
    };
    for action in ["member", "search"] {
        let (decoded, parsed) = BoardState::parse(&state.id(action))
            .map(|(s, a)| (s, a.to_owned()))
            .unwrap();
        assert!(decoded.authorize(999, &parsed).is_ok());
    }
    let reply = member_search_reply(&snapshot, state.clone(), " MEMBER ", None).unwrap();
    assert!(
        serde_json::to_string(&reply.embed)
            .unwrap()
            .contains("30 matches")
    );
    let controls = serde_json::to_value(reply.components).unwrap();
    assert_eq!(
        controls[0]["components"][0]["options"]
            .as_array()
            .unwrap()
            .len(),
        25
    );
    assert!(!controls.to_string().contains("private-handle"));
    let reply = member_search_reply(&snapshot, state.clone(), "member 30", None).unwrap();
    let embed = serde_json::to_value(reply.embed).unwrap();
    assert_eq!(embed["title"], "Member 30 · Activity");
    assert!(embed.to_string().contains("All time"));
    let controls = serde_json::to_value(reply.components).unwrap();
    assert_eq!(controls[0]["components"][0]["label"], "Search again");
    assert!(controls[0]["components"][0].get("options").is_none());
    assert_eq!(
        member_search_reply(&snapshot, state.clone(), "private-handle", None)
            .unwrap()
            .components
            .len(),
        1
    );
    assert!(member_search_reply(&snapshot, state, "  ", None).is_err());
}

#[tokio::test]
async fn restricted_test_mode_enforces_channel_before_serving_commands() {
    let directory = tempfile::tempdir().unwrap();
    let mut app = app(directory.path());
    app.test_channel_id = Some(3000);
    let http = Http::new("offline-test-token");
    let mut command = interaction("rules", 0, json!([]));
    assert!(app.command(&http, &command).await.is_ok());
    command.channel_id = ChannelId::new(3001);
    assert!(
        app.command(&http, &command)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("debugging channel")
    );
    assert!(
        app.check_scope(Some(GuildId::new(123)), ChannelId::new(3001))
            .is_err()
    );
    assert!(
        app.check_scope(Some(GuildId::new(456)), ChannelId::new(3000))
            .is_err()
    );
}

#[tokio::test]
async fn command_dispatch_builds_standings_and_targeted_member_data_offline() {
    let directory = tempfile::tempdir().unwrap();
    let app = app(directory.path());
    let http = Http::new("offline-test-token");
    let command = interaction(
        "leaderboard",
        0,
        json!([
            {"name":"metric","type":3,"value":"voice"},
            {"name":"period","type":3,"value":"2026-11"}
        ]),
    );
    let reply = app.command(&http, &command).await.unwrap();
    let embed = serde_json::to_value(reply.embed).unwrap();
    assert_eq!(embed["title"], "Rent Free · Voice hours");
    assert_eq!(reply.components.len(), 4);
    assert!(embed.get("image").is_none());

    let snapshot = app.repository.snapshot().await.unwrap();
    let member = snapshot
        .standings(Metric::Messages, Period::AllTime)
        .unwrap()[0]
        .id
        .to_string();
    let command = interaction(
        "rank",
        0,
        json!([
            {"name":"member","type":6,"value":member},
            {"name":"period","type":3,"value":"all-time"}
        ]),
    );
    let reply = app.command(&http, &command).await.unwrap();
    let embed = serde_json::to_value(reply.embed).unwrap();
    assert_eq!(
        embed["title"],
        format!(
            "{} · Activity",
            crate::domain::plain_name(&snapshot.members[&member].display_name, 32)
        )
    );
    assert!(embed.get("image").is_none());

    let mut self_rank = command;
    self_rank.data.options.retain(|o| o.name != "member");
    self_rank.user.id = UserId::new(member.parse().unwrap());
    assert!(app.command(&http, &self_rank).await.is_ok());

    let activity = interaction(
        "activity",
        0,
        json!([
            {"name":"member","type":6,"value":member},
            {"name":"month","type":3,"value":"2026-11"}
        ]),
    );
    let reply = app.command(&http, &activity).await.unwrap();
    let embed = serde_json::to_value(reply.embed).unwrap();
    assert!(
        embed["description"]
            .as_str()
            .unwrap()
            .contains("October 2026")
    );
}

#[tokio::test]
async fn staff_guards_run_before_state_mutations_and_recap_work() {
    let directory = tempfile::tempdir().unwrap();
    let app = app(directory.path());
    let http = Http::new("offline-test-token");
    for name in ["setup", "recap"] {
        let denied = interaction(name, 0, json!([]));
        let error = app.command(&http, &denied).await.err().unwrap();
        assert!(error.to_string().contains("Manage Server"));
        let mut missing_permissions = denied;
        missing_permissions.member.as_mut().unwrap().permissions = None;
        assert!(app.command(&http, &missing_permissions).await.is_err());
    }
    assert!(!directory.path().join("state.json").exists());

    let command = interaction("setup", Permissions::ADMINISTRATOR.bits(), json!([]));
    assert!(app.command(&http, &command).await.is_ok());
    assert!(directory.path().join("state.json").exists());
    let preview = interaction(
        "recap",
        Permissions::MANAGE_GUILD.bits(),
        json!([
            {"name":"month","type":3,"value":"2026-10"}
        ]),
    );
    let reply = app.command(&http, &preview).await.unwrap();
    assert!(
        serde_json::to_value(&reply.embed)
            .unwrap()
            .get("image")
            .is_none()
    );
    assert!(app.state.settings().await.deliveries.is_empty());
    assert_eq!(
        serde_json::to_value(reply.embed).unwrap()["title"],
        "Rent Free · October 2026 recap"
    );
}

#[tokio::test]
async fn command_dispatch_rejects_other_guilds_and_bad_periods() {
    let directory = tempfile::tempdir().unwrap();
    let app = app(directory.path());
    let http = Http::new("offline-test-token");
    let mut command = interaction("rules", 0, json!([]));
    command.guild_id = Some(GuildId::new(456));
    assert!(
        app.command(&http, &command)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("different server")
    );
    command.guild_id = None;
    assert!(app.command(&http, &command).await.is_err());
    let command = interaction(
        "leaderboard",
        0,
        json!([
            {"name":"metric","type":3,"value":"level"},
            {"name":"period","type":3,"value":"2026-11"}
        ]),
    );
    assert!(
        app.command(&http, &command)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("lifetime")
    );
    let command = interaction(
        "activity",
        0,
        json!([
            {"name":"month","type":3,"value":"all-time"}
        ]),
    );
    assert!(
        app.command(&http, &command)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("Choose a month")
    );
    let command = interaction(
        "leaderboard",
        0,
        json!([
            {"name":"metric","type":3,"value":"level"}
        ]),
    );
    assert!(app.command(&http, &command).await.is_ok());
}
