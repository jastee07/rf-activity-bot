use std::{collections::BTreeMap, sync::Arc};

use chrono::{NaiveDate, TimeZone, Utc};
use rf_activity_bot::{
    discord::{self, BoardState, recap_due},
    domain::{self, Metric, Month, Period, Snapshot, XpCurve},
    render,
    repository::{ActivityRepository, JsonRepository},
    state::{Delivery, GuildState, StateStore},
};
use serde_json::{Value, json};

fn bytes() -> Vec<u8> {
    let member = |name: &str, messages: u64, voice: f64, level: u64, xp: u64| {
        json!({
            "displayName": name, "username": "secret-handle-never-display",
            "messages": messages + 100, "vcHours": voice + 10.0, "level": level, "xp": xp,
            "womPoints": 20, "messagesByMonth": {"2026-11": messages, "2026-10": 50},
            "vcHoursByMonth": {"2026-11": voice, "2026-10": 2.0},
            "womPointsByFile": {"wom-leaderboard-11-2026.json": 15, "wom-leaderboard-10-2026.json": 5}
        })
    };
    serde_json::to_vec(&json!({
        "1": member("Alice", 100, 1.5, 2, 70),
        "2": member("Bob", 100, 8.5, 2, 50),
        "3": member("Charlie", 90, 2.0, 2, 50),
        "4": member("Zero", 0, 0.0, 1, 0)
    }))
    .unwrap()
}
fn snapshot() -> Snapshot {
    Snapshot::from_json(
        &bytes(),
        Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap(),
        "a".repeat(64),
    )
    .unwrap()
}
fn november() -> Period {
    Period::Month("2026-11".parse().unwrap())
}

#[test]
fn monthly_competition_ranks_and_zero_exclusion() {
    let snapshot = snapshot();
    let rows = snapshot.standings(Metric::Messages, november()).unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| (r.id, r.rank, r.value))
            .collect::<Vec<_>>(),
        vec![("1", 1, 100.0), ("2", 1, 100.0), ("3", 3, 90.0)]
    );
    assert_eq!(
        snapshot
            .standings(Metric::Messages, Period::AllTime)
            .unwrap()
            .len(),
        4
    );
    let voice = snapshot.standings(Metric::Voice, november()).unwrap();
    assert_eq!(
        voice.iter().map(|r| (r.id, r.value)).collect::<Vec<_>>(),
        vec![("2", 8.5), ("3", 2.0), ("1", 1.5)]
    );
}

#[test]
fn level_standings_use_current_level_xp_to_break_ties() {
    let snapshot = snapshot();
    let rows = snapshot.standings(Metric::Level, Period::AllTime).unwrap();
    assert_eq!(
        rows.iter().map(|r| (r.id, r.rank)).collect::<Vec<_>>(),
        vec![("1", 1), ("2", 2), ("3", 2), ("4", 4)]
    );
    assert!(snapshot.standings(Metric::Level, november()).is_err());
}

#[test]
fn unavailable_months_are_not_reported_as_zero() {
    let snapshot = snapshot();
    assert!(
        snapshot
            .standings(Metric::Messages, Period::Month("2026-09".parse().unwrap()))
            .is_err()
    );
    assert!(snapshot.member("999").is_err());
    let embed = serde_json::to_string(
        &render::activity(&snapshot, "1", "2026-10".parse().unwrap()).unwrap(),
    )
    .unwrap();
    assert!(embed.contains("previous month unavailable"));
}

#[test]
fn month_parsing_and_year_boundaries() {
    let january: Month = "2026-01".parse().unwrap();
    assert_eq!(january.previous().to_string(), "2025-12");
    assert_eq!(
        "2024-03".parse::<Month>().unwrap().previous().to_string(),
        "2024-02"
    );
    for bad in [
        "2026-00",
        "2026-13",
        "2026-1",
        "2026-11-01",
        "all",
        "0000-01",
        "2026-💥",
    ] {
        assert!(bad.parse::<Month>().is_err(), "accepted {bad}");
    }
    assert_eq!(
        Period::parse("last-month", january).unwrap().key(),
        "2025-12"
    );
}

#[test]
fn invalid_exports_fail_closed() {
    let original: Value = serde_json::from_slice(&bytes()).unwrap();
    for (field, bad) in [
        ("messages", json!(-1)),
        ("vcHours", json!(-0.1)),
        ("displayName", json!("")),
        ("level", json!(9_007_199_254_740_992_u64)),
    ] {
        let mut value = original.clone();
        value["1"][field] = bad;
        assert!(
            Snapshot::from_json(
                &serde_json::to_vec(&value).unwrap(),
                Utc::now(),
                "a".repeat(64)
            )
            .is_err(),
            "accepted {field}"
        );
    }
    let mut value = original.clone();
    value["1"]["messagesByMonth"] = json!({"2026-13": 3});
    assert!(
        Snapshot::from_json(
            &serde_json::to_vec(&value).unwrap(),
            Utc::now(),
            "a".repeat(64)
        )
        .is_err()
    );
    value = original;
    value["1"]["womPointsByFile"] = json!({"unexpected.json": 5});
    assert!(
        Snapshot::from_json(
            &serde_json::to_vec(&value).unwrap(),
            Utc::now(),
            "a".repeat(64)
        )
        .is_err()
    );
}

#[test]
fn configured_xp_curve_never_invents_progress_or_hides_overflow() {
    let s = snapshot();
    let m = &s.members["1"];
    assert_eq!(
        XpCurve {
            base: 100,
            per_level: 50
        }
        .progress(m),
        Some((70, 200))
    );
    assert_eq!(
        XpCurve {
            base: 0,
            per_level: 0
        }
        .progress(m),
        None
    );
    assert_eq!(
        XpCurve {
            base: 1,
            per_level: u64::MAX
        }
        .progress(m),
        None
    );
    let unconfigured =
        serde_json::to_string(&render::rank(&s, "1", november(), None).unwrap()).unwrap();
    assert!(!unconfigured.contains("XP remaining"));
    let configured = serde_json::to_string(
        &render::rank(
            &s,
            "1",
            november(),
            Some(XpCurve {
                base: 100,
                per_level: 50,
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(configured.contains("130 XP remaining"));
}

#[test]
fn embeds_and_controls_do_not_expose_handles() {
    let mut s = snapshot();
    s.members.get_mut("1").unwrap().display_name = "<script>&\" @everyone **wow**".into();
    let outputs = [
        serde_json::to_string(
            &render::board(&s, Metric::Messages, november(), 0)
                .unwrap()
                .0,
        )
        .unwrap(),
        serde_json::to_string(&render::rank(&s, "1", november(), None).unwrap()).unwrap(),
        serde_json::to_string(&render::recap(&s, "2026-11".parse().unwrap()).unwrap()).unwrap(),
    ];
    assert!(outputs.iter().all(|o| !o.contains("secret-handle")));
    assert!(!domain::discord_name("@everyone **x**\n").contains("@everyone"));
}

#[test]
fn rank_gap_skips_tied_members_and_pagination_clamps() {
    let s = snapshot();
    let embed = serde_json::to_string(&render::rank(&s, "3", november(), None).unwrap()).unwrap();
    assert!(embed.contains("10 messages behind Bob"));
    assert_eq!(
        render::board(&s, Metric::Messages, november(), 999)
            .unwrap()
            .1,
        0
    );
    assert!(
        serde_json::to_string(&render::rank(&s, "4", november(), None).unwrap())
            .unwrap()
            .contains("No activity this month")
    );
}

#[test]
fn persistent_controls_roundtrip_validate_and_enforce_ownership() {
    let state = BoardState {
        owner: 123,
        metric: Metric::Voice,
        period: november(),
        page: 3,
    };
    let id = state.id("next");
    let (decoded, action) = BoardState::parse(&id).unwrap();
    assert_eq!(decoded.id(action), id);
    assert!(decoded.authorize(999, "next").is_err());
    assert!(decoded.authorize(999, "rank").is_ok());
    assert!(decoded.authorize(123, "next").is_ok());
    for bad in [
        "rf1",
        "rf1:0:voice:all:0:next",
        "rf1:1:bad:all:0:next",
        "rf1:1:voice:all:0:evil",
        "rf1:1:voice:all:100001:next",
    ] {
        assert!(BoardState::parse(bad).is_err());
    }
    let json = serde_json::to_value(state.components(&snapshot(), 4)).unwrap();
    assert_eq!(json.as_array().unwrap().len(), 4);
    assert_eq!(json[3]["components"][0]["disabled"], false);
    assert_eq!(json[3]["components"][1]["disabled"], true);
    assert_eq!(json[2]["components"][0]["type"], 5);
    assert_eq!(json[2]["components"][0]["max_values"], 1);
    assert!(json[2]["components"][0].get("options").is_none());
}

#[test]
fn staff_commands_have_discord_permission_defaults() {
    let commands = discord::commands()
        .into_iter()
        .map(|c| serde_json::to_value(c).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(commands.len(), 6);
    for command in commands {
        assert_eq!(command["dm_permission"], false);
        if ["setup", "recap"].contains(&command["name"].as_str().unwrap()) {
            assert_eq!(command["default_member_permissions"], "32");
        }
    }
}

#[test]
fn runtime_permissions_fail_closed_and_recognize_administrators() {
    use serenity::all::Permissions;
    assert!(!discord::can_manage_server(None));
    assert!(!discord::can_manage_server(Some(Permissions::empty())));
    assert!(!discord::can_manage_server(Some(
        Permissions::MANAGE_MESSAGES
    )));
    assert!(discord::can_manage_server(Some(Permissions::MANAGE_GUILD)));
    assert!(discord::can_manage_server(Some(Permissions::ADMINISTRATOR)));
}

#[tokio::test]
async fn repository_refreshes_changed_data_and_rejects_corruption() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("activity.json");
    std::fs::write(&path, bytes()).unwrap();
    let repo = JsonRepository::new(path.clone());
    let first = repo.snapshot().await.unwrap();
    assert!(Arc::ptr_eq(&first, &repo.snapshot().await.unwrap()));
    let mut value: Value = serde_json::from_slice(&bytes()).unwrap();
    value["1"]["messagesByMonth"]["2026-11"] = json!(222);
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    let next = repo.snapshot().await.unwrap();
    assert_ne!(first.fingerprint, next.fingerprint);
    assert_eq!(
        next.standings(Metric::Messages, november()).unwrap()[0].value,
        222.0
    );
    std::fs::write(&path, b"broken").unwrap();
    assert!(repo.snapshot().await.is_err()); // Do not silently serve cached data as current.
}

#[tokio::test]
async fn delivery_reservations_survive_restart_and_prevent_duplicates() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.json");
    let month: Month = "2026-11".parse().unwrap();
    {
        let state = StateStore::open(path.clone(), 123).unwrap();
        assert!(state.configure(None, Some(true)).await.is_err());
        state.configure(Some(55), Some(true)).await.unwrap();
        let (a, b) = tokio::join!(state.reserve(month, 55), state.reserve(month, 55));
        assert_ne!(a.is_ok(), b.is_ok());
        assert!(state.reserve(month, 55).await.is_err());
        assert!(StateStore::open(path.clone(), 123).is_err()); // One process per state file.
    }
    {
        let state = StateStore::open(path.clone(), 123).unwrap();
        assert!(matches!(
            state.settings().await.deliveries[&month],
            Delivery::Pending { .. }
        ));
        assert!(state.reserve(month, 55).await.is_err());
        state.clear_pending(month).await.unwrap();
        state.reserve(month, 55).await.unwrap();
        state.mark_sent(month, 55, 987).await.unwrap();
        assert!(state.clear_pending(month).await.is_err());
    }
    let state = StateStore::open(path.clone(), 123).unwrap();
    assert!(matches!(
        state.settings().await.deliveries[&month],
        Delivery::Sent {
            message_id: 987,
            ..
        }
    ));
    drop(state);
    assert!(StateStore::open(path.clone(), 456).is_err());
    std::fs::write(&path, b"corrupt").unwrap();
    assert!(StateStore::open(path, 123).is_err());
}

#[tokio::test]
async fn automatic_publish_reservation_rechecks_settings_after_preparation() {
    let directory = tempfile::tempdir().unwrap();
    let state = StateStore::open(directory.path().join("state.json"), 123).unwrap();
    let month: Month = "2026-11".parse().unwrap();
    let enabled = state
        .configure(Some(55), Some(true))
        .await
        .unwrap()
        .enabled_at;
    state.configure(None, Some(false)).await.unwrap();
    assert!(state.reserve_for_publish(month, 55, enabled).await.is_err());
    assert!(state.settings().await.deliveries.is_empty());
    let enabled = state.configure(None, Some(true)).await.unwrap().enabled_at;
    state.configure(Some(66), None).await.unwrap();
    assert!(state.reserve_for_publish(month, 55, enabled).await.is_err());
    assert!(state.reserve_for_publish(month, 66, enabled).await.is_ok());
}

#[test]
fn scheduler_requires_finished_complete_month_and_never_backfills_on_enable() {
    let november: Month = "2026-11".parse().unwrap();
    let mut settings = GuildState {
        auto_recap: true,
        recap_channel: Some(55),
        enabled_at: Some(Utc.with_ymd_and_hms(2026, 11, 30, 0, 0, 0).unwrap()),
        deliveries: BTreeMap::new(),
    };
    let now = Utc.with_ymd_and_hms(2026, 12, 1, 6, 0, 0).unwrap();
    let complete = NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
    assert_eq!(recap_due(now, &settings, complete), Some(november));
    assert_eq!(
        recap_due(now - chrono::Duration::seconds(1), &settings, complete),
        None
    );
    assert_eq!(
        recap_due(now, &settings, complete.pred_opt().unwrap()),
        None
    );
    settings.enabled_at = Some(now);
    assert_eq!(recap_due(now, &settings, complete), None);
    settings.enabled_at = Some(now - chrono::Duration::days(1));
    settings.deliveries.insert(
        november,
        Delivery::Pending {
            started_at: now,
            channel_id: 55,
        },
    );
    assert_eq!(recap_due(now, &settings, complete), None);
    settings.deliveries.clear();
    settings.auto_recap = false;
    assert_eq!(recap_due(now, &settings, complete), None);
}

#[tokio::test]
async fn watermark_must_bind_to_an_exact_export() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("watermark.json");
    std::fs::write(&path, br#"{"completeThrough":"2026-10-31"}"#).unwrap();
    assert!(discord::read_watermark(&path).await.is_err());
    std::fs::write(
        &path,
        serde_json::to_vec(&json!({"completeThrough":"2026-10-31","sha256":"a".repeat(64)}))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        discord::read_watermark(&path).await.unwrap().sha256,
        "a".repeat(64)
    );
}

#[test]
fn sample_export_values_match_every_member_and_month() {
    // Independent checks against raw keys/values: catch mapping errors across the synthetic sample export.
    let bytes = include_bytes!("../examples/activity.json");
    let raw: BTreeMap<String, Value> = serde_json::from_slice(bytes).unwrap();
    let s = Snapshot::from_json(bytes, Utc::now(), "a".repeat(64)).unwrap();
    assert_eq!(s.members.len(), raw.len());
    for (id, value) in raw {
        let member = &s.members[&id];
        assert_eq!(member.display_name, value["displayName"].as_str().unwrap());
        assert_eq!(member.messages, value["messages"].as_u64().unwrap());
        assert_eq!(member.vc_hours, value["vcHours"].as_f64().unwrap());
        assert_eq!(member.wom_points, value["womPoints"].as_u64().unwrap());
        for (month, total) in value["messagesByMonth"].as_object().unwrap() {
            assert_eq!(
                member.value(Metric::Messages, Period::Month(month.parse().unwrap())),
                total.as_f64().unwrap()
            );
        }
        for (month, total) in value["vcHoursByMonth"].as_object().unwrap() {
            assert_eq!(
                member.value(Metric::Voice, Period::Month(month.parse().unwrap())),
                total.as_f64().unwrap()
            );
        }
        for (file, total) in value["womPointsByFile"].as_object().unwrap() {
            let components: Vec<_> = file.trim_end_matches(".json").split('-').collect();
            let month: Month = format!(
                "{}-{:02}",
                components[3],
                components[2].parse::<u32>().unwrap()
            )
            .parse()
            .unwrap();
            assert_eq!(
                member.value(Metric::Wom, Period::Month(month)),
                total.as_f64().unwrap()
            );
        }
    }
}

#[test]
fn offline_cli_validates_sources_and_writes_hash_bound_watermarks() {
    use std::process::Command;
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("activity.json");
    let watermark = directory.path().join("watermark.json");
    std::fs::write(&data, bytes()).unwrap();
    let binary = env!("CARGO_BIN_EXE_rf-activity-bot");
    let check = Command::new(binary)
        .current_dir(directory.path())
        .args(["--data", data.to_str().unwrap(), "check"])
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
    let stdout = String::from_utf8(check.stdout).unwrap();
    assert!(stdout.contains("Valid activity export: 4 members"));
    let hash = stdout
        .lines()
        .find_map(|line| line.strip_prefix("SHA-256: "))
        .unwrap();
    let mark = Command::new(binary)
        .current_dir(directory.path())
        .args([
            "--data",
            data.to_str().unwrap(),
            "--watermark",
            watermark.to_str().unwrap(),
            "mark-complete",
            "--through",
            "2026-10-31",
        ])
        .output()
        .unwrap();
    assert!(
        mark.status.success(),
        "{}",
        String::from_utf8_lossy(&mark.stderr)
    );
    let value: Value = serde_json::from_slice(&std::fs::read(&watermark).unwrap()).unwrap();
    assert_eq!(value["completeThrough"], "2026-10-31");
    assert_eq!(value["sha256"], hash);
    std::fs::write(&data, b"bad json").unwrap();
    let check = Command::new(binary)
        .current_dir(directory.path())
        .args(["--data", data.to_str().unwrap(), "check"])
        .output()
        .unwrap();
    assert!(!check.status.success());
}
