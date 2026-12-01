//! Discord Components V2 layout sent through Serenity's normal rate-limited HTTP client.
use serde_json::{Value, json};
use serenity::builder::{CreateActionRow, CreateEmbed};

pub const COMPONENTS_V2: u64 = 1 << 15;

fn text(content: impl Into<String>) -> Value {
    json!({"type": 10, "content": content.into()})
}

fn separator() -> Value {
    json!({"type": 14, "divider": true, "spacing": 1})
}

fn heading(value: &str) -> String {
    let mut escaped = String::new();
    for c in crate::domain::plain_name(value, 256).chars() {
        if "\\*_~`|><[]()#".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
        if c == '@' {
            escaped.push('\u{200b}');
        }
    }
    escaped
}

/// Keep data formatting shared with the existing presentation layer, but send only
/// native components. No legacy embed or generated image is included in the response.
pub fn message(embed: &CreateEmbed, controls: &[CreateActionRow]) -> Value {
    let data = serde_json::to_value(embed).expect("embed serialization is infallible");
    let title = heading(data["title"].as_str().unwrap_or("Rent Free"));
    let fields = data["fields"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let period = fields
        .iter()
        .find(|f| f["name"] == "Period")
        .and_then(|f| f["value"].as_str());
    let standings = fields
        .iter()
        .find(|f| f["name"] == "Standings")
        .and_then(|f| f["value"].as_str());
    let subtitle = [period, standings]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    let mut children = vec![text(if subtitle.is_empty() {
        format!("## {title}")
    } else {
        format!("## {title}\n-# {subtitle}")
    })];

    if let Some(description) = data["description"].as_str().filter(|s| !s.is_empty()) {
        children.push(separator());
        // Give the podium its own block, without losing tied ranks or page boundaries.
        if standings.is_some() {
            let (podium, rest): (Vec<_>, Vec<_>) = description.lines().partition(|line| {
                line.starts_with('🥇') || line.starts_with('🥈') || line.starts_with('🥉')
            });
            if !podium.is_empty() {
                children.push(text(podium.join("\n\n")));
            }
            if !podium.is_empty() && !rest.is_empty() {
                children.push(separator());
            }
            if !rest.is_empty() {
                children.push(text(rest.join("\n")));
            }
        } else {
            children.push(text(description));
        }
    }

    let mut inline = Vec::new();
    for field in fields {
        if field["name"] == "Period" || field["name"] == "Standings" {
            continue;
        }
        let name = field["name"].as_str().unwrap_or("");
        let value = field["value"].as_str().unwrap_or("");
        if field["inline"].as_bool() == Some(true) {
            inline.push(format!("**{name}**  {value}"));
        } else {
            flush_inline(&mut children, &mut inline);
            children.push(separator());
            children.push(text(format!("### {name}\n{value}")));
        }
    }
    flush_inline(&mut children, &mut inline);

    if !controls.is_empty() {
        children.push(separator());
        children.extend(
            controls
                .iter()
                .map(|row| serde_json::to_value(row).expect("control serialization is infallible")),
        );
    }
    if let Some(footer) = data["footer"]["text"].as_str() {
        children.push(text(format!("-# {footer}")));
    }

    json!({
        "flags": COMPONENTS_V2,
        "content": null,
        "embeds": [],
        "attachments": [],
        "allowed_mentions": {"parse": [], "replied_user": false},
        "components": [{"type":17, "accent_color":data["color"].as_u64().unwrap_or(0x2edb70), "components":children}]
    })
}

fn flush_inline(children: &mut Vec<Value>, inline: &mut Vec<String>) {
    if inline.is_empty() {
        return;
    }
    children.push(separator());
    // Up to three metrics per block, with intentional line breaks that remain readable on mobile.
    for row in inline.chunks(3) {
        children.push(text(row.join("\n")));
    }
    inline.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        discord::BoardState,
        domain::{Metric, Period, Snapshot},
        render,
    };
    use serenity::all::{ComponentInteraction, Message};

    fn snapshot() -> Snapshot {
        Snapshot::from_json(
            include_bytes!("../examples/activity.json"),
            chrono::Utc::now(),
            "a".repeat(64),
        )
        .unwrap()
    }
    fn board() -> Value {
        let snapshot = snapshot();
        let period = Period::Month("2026-11".parse().unwrap());
        let controls = BoardState {
            owner: 1,
            metric: Metric::Messages,
            period,
            page: 0,
        }
        .components(&snapshot, 16);
        message(
            &render::board(&snapshot, Metric::Messages, period, 0)
                .unwrap()
                .0,
            &controls,
        )
    }
    fn count(node: &Value) -> usize {
        1 + node["components"]
            .as_array()
            .map(|children| children.iter().map(count).sum::<usize>())
            .unwrap_or(0)
    }

    #[test]
    fn native_payload_groups_standings_controls_and_metadata_without_embeds_or_images() {
        let value = board();
        assert_eq!(value["flags"], 32768);
        assert_eq!(value["embeds"], json!([]));
        assert_eq!(value["attachments"], json!([]));
        assert!(value["content"].is_null());
        assert_eq!(value["components"][0]["type"], 17);
        assert_eq!(value["components"][0]["accent_color"], 0x2edb70);
        let children = value["components"][0]["components"].as_array().unwrap();
        assert!(
            children[0]["content"]
                .as_str()
                .unwrap()
                .contains("November 2026")
        );
        assert_eq!(children.iter().filter(|c| c["type"] == 1).count(), 4);
        assert!(children.iter().any(|c| c["type"] == 14));
        assert!(
            children.last().unwrap()["content"]
                .as_str()
                .unwrap()
                .starts_with("-# Source file modified")
        );
        let text: Vec<_> = children
            .iter()
            .filter_map(|c| c["content"].as_str())
            .collect();
        assert!(text.iter().map(|t| t.chars().count()).sum::<usize>() <= 4000);
        assert!(count(&value["components"][0]) <= 40);
        assert_eq!(value["allowed_mentions"]["parse"], json!([]));
    }

    #[test]
    fn gateway_component_interaction_with_native_message_decodes_for_existing_handlers() {
        let mut raw_message = serde_json::to_value(Message::default()).unwrap();
        raw_message["id"] = json!("1000");
        raw_message["channel_id"] = json!("3000");
        raw_message["author"]["id"] = json!("2000");
        raw_message["components"] = board()["components"].clone();
        raw_message["flags"] = json!(32768);
        let interaction:ComponentInteraction = serde_json::from_value(json!({
            "id":"4000","application_id":"2000","guild_id":"123","channel_id":"3000",
            "token":"offline-test-token","version":1,"locale":"en-US","entitlements":[],"attachment_size_limit":10_000_000,
            "data":{"custom_id":"rf1:1:messages:2026-11:0:next","component_type":2},
            "user":{"id":"1","username":"offline","discriminator":"0","avatar":null},
            "message":raw_message
        })).unwrap();
        let (state, action) = BoardState::parse(&interaction.data.custom_id).unwrap();
        assert_eq!(action, "next");
        assert!(state.authorize(interaction.user.id.get(), action).is_ok());
        // Stable Serenity intentionally ignores unsupported display containers.
        // The handler uses data.custom_id/kind, not message.components.
        assert!(interaction.message.components.is_empty());
        assert!(matches!(
            interaction.data.kind,
            serenity::all::ComponentInteractionDataKind::Button
        ));
    }

    #[test]
    fn member_and_recap_native_messages_retain_all_metrics() {
        let snapshot = snapshot();
        let period = Period::Month("2026-11".parse().unwrap());
        let id = snapshot.members.keys().next().unwrap();
        let rank = message(&render::rank(&snapshot, id, period, None).unwrap(), &[]).to_string();
        for label in [
            "Messages",
            "Voice",
            "WOM points",
            "Discord level",
            "Current level XP",
        ] {
            assert!(rank.contains(label));
        }
        let recap = message(
            &render::recap(&snapshot, "2026-10".parse().unwrap()).unwrap(),
            &[],
        );
        assert_eq!(recap["components"][0]["accent_color"], 0xf0d478);
        assert_eq!(recap["embeds"], json!([]));
    }
}
