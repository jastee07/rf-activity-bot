use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context as _, Result, bail, ensure};
use chrono::{DateTime, Datelike, NaiveDate, Timelike, Utc};
use serde::Deserialize;
use serenity::{all::*, async_trait};

use crate::{
    domain::{Metric, Month, Period, Snapshot, XpCurve, require_month},
    native, render,
    repository::ActivityRepository,
    state::StateStore,
};

pub struct App {
    pub guild_id: u64,
    pub test_channel_id: Option<u64>,
    pub repository: Arc<dyn ActivityRepository>,
    pub state: StateStore,
    pub curve: Option<XpCurve>,
    pub watermark_path: PathBuf,
}

#[derive(Clone, Debug)]
pub struct BoardState {
    pub owner: u64,
    pub metric: Metric,
    pub period: Period,
    pub page: usize,
}
impl BoardState {
    pub fn id(&self, action: &str) -> String {
        format!(
            "rf1:{}:{}:{}:{}:{action}",
            self.owner,
            self.metric.key(),
            self.period.key(),
            self.page
        )
    }
    pub fn parse(id: &str) -> Result<(Self, &str)> {
        let parts: Vec<_> = id.split(':').collect();
        ensure!(
            id.len() <= 100 && parts.len() == 6 && parts[0] == "rf1",
            "This control is no longer supported. Run /leaderboard again."
        );
        let owner = parts[1].parse::<u64>()?;
        let metric = parts[2].parse()?;
        let period = Period::parse(parts[3], Month::current())?;
        let page = parts[4].parse::<usize>()?;
        ensure!(owner > 0 && page <= 100_000, "Invalid leaderboard control.");
        ensure!(
            [
                "metric", "period", "prev", "next", "rank", "member", "search"
            ]
            .contains(&parts[5]),
            "Unknown leaderboard control."
        );
        Ok((
            Self {
                owner,
                metric,
                period,
                page,
            },
            parts[5],
        ))
    }
    pub fn authorize(&self, actor: u64, action: &str) -> Result<()> {
        ensure!(
            matches!(action, "rank" | "member" | "search") || self.owner == actor,
            "These controls belong to the person who opened this board. Run /leaderboard to open your own."
        );
        Ok(())
    }

    pub fn components(&self, snapshot: &Snapshot, pages: usize) -> Vec<CreateActionRow> {
        let metrics = Metric::ALL
            .into_iter()
            .map(|m| {
                CreateSelectMenuOption::new(m.label(), m.key()).default_selection(m == self.metric)
            })
            .collect();
        let metric = CreateActionRow::SelectMenu(CreateSelectMenu::new(
            self.id("metric"),
            CreateSelectMenuKind::String { options: metrics },
        ));
        let mut periods = vec![
            CreateSelectMenuOption::new("All time", "all")
                .default_selection(self.period == Period::AllTime),
        ];
        let mut months = snapshot.months(self.metric);
        // Keep the selected month available even if it falls outside the latest 24.
        if let Period::Month(month) = self.period {
            months.retain(|m| *m != month);
            months.insert(0, month);
        }
        periods.extend(months.into_iter().take(24).map(|m| {
            CreateSelectMenuOption::new(m.label(), m.to_string())
                .default_selection(self.period == Period::Month(m))
        }));
        let period = CreateActionRow::SelectMenu(
            CreateSelectMenu::new(
                self.id("period"),
                CreateSelectMenuKind::String { options: periods },
            )
            .disabled(self.metric == Metric::Level),
        );
        let buttons = CreateActionRow::Buttons(vec![
            CreateButton::new(self.id("prev"))
                .label("Previous")
                .disabled(self.page == 0),
            CreateButton::new(self.id("next"))
                .label("Next")
                .disabled(self.page + 1 >= pages),
            CreateButton::new(self.id("rank"))
                .label("My Rank")
                .style(ButtonStyle::Success),
        ]);
        let members = CreateActionRow::SelectMenu(
            CreateSelectMenu::new(
                self.id("member"),
                CreateSelectMenuKind::User {
                    default_users: None,
                },
            )
            .placeholder("Search server members…")
            .min_values(1)
            .max_values(1),
        );
        vec![metric, period, members, buttons]
    }
}

fn string<'a>(command: &'a CommandInteraction, name: &str) -> Option<&'a str> {
    command
        .data
        .options
        .iter()
        .find(|o| o.name == name)
        .and_then(|o| o.value.as_str())
}
fn boolean(command: &CommandInteraction, name: &str) -> Option<bool> {
    command
        .data
        .options
        .iter()
        .find(|o| o.name == name)
        .and_then(|o| o.value.as_bool())
}
fn user(command: &CommandInteraction) -> String {
    command
        .data
        .options
        .iter()
        .find(|o| o.name == "member")
        .and_then(|o| o.value.as_user_id())
        .unwrap_or(command.user.id)
        .to_string()
}
fn period(command: &CommandInteraction, default: &str) -> Result<Period> {
    Period::parse(
        string(command, "period")
            .or_else(|| string(command, "month"))
            .unwrap_or(default),
        Month::current(),
    )
}
fn staff(command: &CommandInteraction) -> bool {
    can_manage_server(command.member.as_ref().and_then(|m| m.permissions))
}
pub fn can_manage_server(permissions: Option<Permissions>) -> bool {
    permissions
        .is_some_and(|p| p.intersects(Permissions::MANAGE_GUILD | Permissions::ADMINISTRATOR))
}
fn require_staff(command: &CommandInteraction) -> Result<()> {
    ensure!(
        staff(command),
        "This command requires Manage Server permission."
    );
    Ok(())
}
fn no_mentions() -> CreateAllowedMentions {
    CreateAllowedMentions::new()
        .all_users(false)
        .all_roles(false)
        .everyone(false)
        .replied_user(false)
}

struct Reply {
    embed: CreateEmbed,
    components: Vec<CreateActionRow>,
}
impl Reply {
    fn embed(embed: CreateEmbed) -> Self {
        Self {
            embed,
            components: vec![],
        }
    }
    fn payload(&self) -> serde_json::Value {
        native::message(&self.embed, &self.components)
    }
    async fn edit(self, http: &Http, token: &str) -> Result<()> {
        http.edit_original_interaction_response(token, &self.payload(), vec![])
            .await
            .context("Cannot update the Discord message.")?;
        Ok(())
    }
}

impl App {
    fn check_scope(&self, guild_id: Option<GuildId>, channel_id: ChannelId) -> Result<()> {
        ensure!(
            guild_id.map(|id| id.get()) == Some(self.guild_id),
            "This bot is configured for a different server."
        );
        ensure!(
            self.test_channel_id.is_none_or(|id| id == channel_id.get()),
            "This test build is restricted to the debugging channel."
        );
        Ok(())
    }
    fn board_reply(&self, snapshot: &Snapshot, mut state: BoardState) -> Result<Reply> {
        let (embed, page) = render::board(snapshot, state.metric, state.period, state.page)?;
        state.page = page;
        let pages = snapshot
            .standings(state.metric, state.period)?
            .len()
            .div_ceil(render::PAGE_SIZE)
            .max(1);
        Ok(Reply {
            embed,
            components: state.components(snapshot, pages),
        })
    }

    async fn rank_reply(&self, snapshot: &Snapshot, id: &str, period: Period) -> Result<Reply> {
        Ok(Reply::embed(render::rank(
            snapshot, id, period, self.curve,
        )?))
    }

    async fn command(&self, http: &Http, command: &CommandInteraction) -> Result<Reply> {
        self.check_scope(command.guild_id, command.channel_id)?;
        if command.data.name == "rules" {
            return Ok(Reply::embed(render::rules()));
        }
        if command.data.name == "setup" {
            return self.setup(http, command).await;
        }
        if command.data.name == "recap" {
            return self.recap_command(http, command).await;
        }
        let snapshot = self.repository.snapshot().await.context(
            "Activity data could not be loaded. Ask staff to run rf-activity-bot check.",
        )?;
        match command.data.name.as_str() {
            "leaderboard" => {
                let metric = string(command, "metric")
                    .unwrap_or("messages")
                    .parse::<Metric>()?;
                let default = if metric == Metric::Level {
                    "all"
                } else {
                    "this-month"
                };
                self.board_reply(
                    &snapshot,
                    BoardState {
                        owner: command.user.id.get(),
                        metric,
                        period: period(command, default)?,
                        page: 0,
                    },
                )
            }
            "rank" => {
                self.rank_reply(&snapshot, &user(command), period(command, "this-month")?)
                    .await
            }
            "activity" => Ok(Reply::embed(render::activity(
                &snapshot,
                &user(command),
                require_month(period(command, "this-month")?)?,
            )?)),
            _ => bail!("Unknown command. Re-register this bot’s commands."),
        }
    }

    async fn setup(&self, http: &Http, command: &CommandInteraction) -> Result<Reply> {
        require_staff(command)?;
        let channel = command
            .data
            .options
            .iter()
            .find(|o| o.name == "recap_channel")
            .and_then(|o| o.value.as_channel_id());
        if let Some(channel) = channel {
            ensure!(
                self.test_channel_id.is_none_or(|id| id == channel.get()),
                "Test recaps must stay in the debugging channel."
            );
            let target = channel
                .to_channel(http)
                .await
                .context("Cannot inspect the recap channel.")?
                .guild()
                .context("Choose a server text channel.")?;
            ensure!(
                target.guild_id.get() == self.guild_id
                    && matches!(target.kind, ChannelType::Text | ChannelType::News),
                "Choose a text or announcement channel in this server."
            );
        }
        if let Some(month) = string(command, "clear_pending") {
            ensure!(
                boolean(command, "confirm_no_post") == Some(true),
                "Inspect the recap channel first, then set confirm_no_post:true if no recap was posted."
            );
            self.state.clear_pending(month.parse()?).await?;
        }
        let settings = self
            .state
            .configure(channel.map(|id| id.get()), boolean(command, "auto_recap"))
            .await?;
        let channel = settings
            .recap_channel
            .map(|id| format!("<#{id}>"))
            .unwrap_or_else(|| "Not configured".into());
        let pending = settings
            .deliveries
            .iter()
            .filter_map(|(month, delivery)| {
                matches!(delivery, crate::state::Delivery::Pending { .. })
                    .then_some(month.to_string())
            })
            .collect::<Vec<_>>();
        let watermark = read_watermark(&self.watermark_path)
            .await
            .map(|w| w.complete_through.to_string())
            .unwrap_or_else(|_| {
                "Not available — automatic publishing waits for a completeness watermark".into()
            });
        let source = match self.repository.snapshot().await {
            Ok(snapshot) => render::source_status(&snapshot),
            Err(_) => "Activity source unavailable; check the bot logs.".into(),
        };
        let embed = CreateEmbed::new().title("Rent Free · Bot settings").color(0x2edb70)
            .field("Activity source", source, false)
            .field("Recap channel", channel, false)
            .field("Automatic monthly recap", if settings.auto_recap { "Enabled" } else { "Disabled" }, true)
            .field("Complete through", watermark, false)
            .field("Pending deliveries", if pending.is_empty() { "None".into() } else { pending.join(", ") }, false)
            .field("Schedule", "Previous calendar month, after 06:00 UTC on the 1st. Requires complete-through watermark. No historical backfill on enable.", false)
            .field("Recovery", "A pending delivery needs inspection in its channel. If no recap was posted, use clear_pending with confirm_no_post:true. Sent recaps are never automatically reposted.", false);
        Ok(Reply::embed(embed))
    }

    async fn recap_command(&self, http: &Http, command: &CommandInteraction) -> Result<Reply> {
        require_staff(command)?;
        let month = require_month(period(command, "last-month")?)?;
        let snapshot = self
            .repository
            .snapshot()
            .await
            .context("Activity data could not be loaded.")?;
        let embed = render::recap(&snapshot, month)?;
        if boolean(command, "publish") == Some(true) {
            ensure!(
                month < Month::current(),
                "Publish only a finished calendar month. Leave publish:false to preview current activity."
            );
            let channel = self
                .state
                .settings()
                .await
                .recap_channel
                .context("Choose a recap channel with /setup first.")?;
            self.publish(http, month, channel, embed, None).await?;
            return Ok(Reply::embed(
                CreateEmbed::new()
                    .title("Recap published")
                    .description(format!("{} recap sent to <#{channel}>.", month.label()))
                    .color(0x2edb70),
            ));
        }
        Ok(Reply {
            embed,
            components: vec![],
        })
    }

    async fn publish(
        &self,
        http: &Http,
        month: Month,
        channel: u64,
        embed: CreateEmbed,
        automatic_enabled_at: Option<DateTime<Utc>>,
    ) -> Result<()> {
        ensure!(
            self.test_channel_id.is_none_or(|id| id == channel),
            "Test recaps must stay in the debugging channel."
        );
        self.state
            .reserve_for_publish(month, channel, automatic_enabled_at)
            .await?;
        let message = http.send_message(ChannelId::new(channel), vec![], &native::message(&embed, &[])).await
            .context("Recap delivery could not be confirmed. Inspect the channel and pending status before retrying.")?;
        self.state.mark_sent(month, channel, message.id.get()).await.context("Recap was sent, but delivery history could not be saved. Inspect pending status before retrying.")?;
        Ok(())
    }

    async fn component(
        &self,
        ctx: &Context,
        interaction: &ComponentInteraction,
        acknowledged: &mut bool,
    ) -> Result<()> {
        self.check_scope(interaction.guild_id, interaction.channel_id)?;
        let (mut state, action) = BoardState::parse(&interaction.data.custom_id)?;
        state.authorize(interaction.user.id.get(), action)?;
        let selected = if action == "member" {
            Some(selected_member(&interaction.data.kind)?)
        } else {
            None
        };
        if selected.as_deref() == Some("search") || action == "search" {
            state.owner = interaction.user.id.get();
            interaction
                .create_response(
                    &ctx.http,
                    CreateInteractionResponse::Modal(
                        CreateModal::new(state.id("search"), "Find a member").components(vec![
                            CreateActionRow::InputText(
                                CreateInputText::new(
                                    InputTextStyle::Short,
                                    "Member display name",
                                    "query",
                                )
                                .placeholder("Type part of their name")
                                .min_length(1)
                                .max_length(100),
                            ),
                        ]),
                    ),
                )
                .await?;
            *acknowledged = true;
            return Ok(());
        }
        let response = if matches!(action, "rank" | "member") {
            CreateInteractionResponse::Defer(
                CreateInteractionResponseMessage::new().ephemeral(true),
            )
        } else {
            CreateInteractionResponse::Acknowledge
        };
        interaction.create_response(&ctx.http, response).await?;
        *acknowledged = true;
        let snapshot = self
            .repository
            .snapshot()
            .await
            .context("Activity data could not be loaded.")?;
        if matches!(action, "rank" | "member") {
            // Level boards have no monthly period; personal stats still show lifetime activity.
            match self
                .rank_reply(
                    &snapshot,
                    selected
                        .as_deref()
                        .unwrap_or(&interaction.user.id.to_string()),
                    state.period,
                )
                .await
            {
                Ok(reply) => {
                    reply.edit(&ctx.http, &interaction.token).await?;
                }
                Err(error) => {
                    interaction
                        .edit_response(
                            &ctx.http,
                            EditInteractionResponse::new()
                                .content(error.to_string())
                                .allowed_mentions(no_mentions()),
                        )
                        .await?;
                }
            }
            return Ok(());
        }
        match action {
            "prev" => state.page = state.page.saturating_sub(1),
            "next" => state.page = state.page.saturating_add(1),
            "metric" | "period" => {
                let ComponentInteractionDataKind::StringSelect { values } = &interaction.data.kind
                else {
                    bail!("Invalid dropdown selection.")
                };
                let value = values.first().context("Choose an option.")?;
                if action == "metric" {
                    state.metric = value.parse()?;
                    if state.metric == Metric::Level {
                        state.period = Period::AllTime;
                    }
                } else {
                    state.period = Period::parse(value, Month::current())?;
                }
                state.page = 0;
            }
            _ => bail!("Unknown control."),
        }
        let reply = self.board_reply(&snapshot, state)?;
        reply.edit(&ctx.http, &interaction.token).await?;
        Ok(())
    }

    async fn member_search(&self, interaction: &ModalInteraction) -> Result<Reply> {
        self.check_scope(interaction.guild_id, interaction.channel_id)?;
        let (state, action) = BoardState::parse(&interaction.data.custom_id)?;
        ensure!(
            action == "search" && state.owner == interaction.user.id.get(),
            "Open member search from the leaderboard first."
        );
        let query = interaction
            .data
            .components
            .iter()
            .flat_map(|row| &row.components)
            .find_map(|component| {
                if let ActionRowComponent::InputText(input) = component {
                    (input.custom_id == "query")
                        .then_some(input.value.as_deref())
                        .flatten()
                } else {
                    None
                }
            })
            .context("Enter a member display name.")?;
        let snapshot = self
            .repository
            .snapshot()
            .await
            .context("Activity data could not be loaded.")?;
        member_search_reply(&snapshot, state, query, self.curve)
    }
}

fn selected_member(kind: &ComponentInteractionDataKind) -> Result<String> {
    match kind {
        ComponentInteractionDataKind::UserSelect { values } => {
            ensure!(values.len() == 1, "Choose one member.");
            Ok(values[0].to_string())
        }
        // Preserve controls on older messages and display-name search results.
        ComponentInteractionDataKind::StringSelect { values } => {
            ensure!(values.len() == 1, "Choose one member.");
            Ok(values[0].clone())
        }
        _ => bail!("Invalid member selection."),
    }
}

fn member_search_reply(
    snapshot: &Snapshot,
    state: BoardState,
    query: &str,
    curve: Option<XpCurve>,
) -> Result<Reply> {
    let query = query.trim().to_lowercase();
    ensure!(!query.is_empty(), "Enter a member display name.");
    let mut matches: Vec<_> = snapshot
        .members
        .iter()
        .filter(|(_, member)| member.display_name.to_lowercase().contains(&query))
        .collect();
    matches.sort_by(|(id_a, a), (id_b, b)| {
        a.display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase())
            .then_with(|| id_a.cmp(id_b))
    });
    let count = matches.len();
    if count == 1 {
        return Ok(Reply {
            embed: render::rank(snapshot, matches[0].0, state.period, curve)?,
            components: vec![CreateActionRow::Buttons(vec![
                CreateButton::new(state.id("search"))
                    .label("Search again")
                    .style(ButtonStyle::Secondary),
            ])],
        });
    }
    let description = if count == 0 {
        "No matching display names. Use Search again to try another name.".to_owned()
    } else if count > 25 {
        format!(
            "{count} matches. Showing the first 25; search with more of the name to narrow the list. Select someone for their {} rank card.",
            state.period.label()
        )
    } else {
        format!(
            "{count} matching member{}. Select someone for their {} rank card.",
            if count == 1 { "" } else { "s" },
            state.period.label()
        )
    };
    let options = matches
        .into_iter()
        .take(25)
        .map(|(id, member)| {
            CreateSelectMenuOption::new(crate::domain::plain_name(&member.display_name, 100), id)
        })
        .collect::<Vec<_>>();
    // Always offer another search, including when the first query finds no one.
    let search = CreateActionRow::Buttons(vec![
        CreateButton::new(state.id("search"))
            .label("Search again")
            .style(ButtonStyle::Secondary),
    ]);
    let mut components = Vec::new();
    if !options.is_empty() {
        components.push(CreateActionRow::SelectMenu(
            CreateSelectMenu::new(state.id("member"), CreateSelectMenuKind::String { options })
                .placeholder("Choose a member…")
                .min_values(1)
                .max_values(1),
        ));
    }
    components.push(search);
    Ok(Reply {
        embed: CreateEmbed::new()
            .title("Find a member")
            .description(description)
            .color(0x2edb70),
        components,
    })
}

pub struct Handler {
    pub app: Arc<App>,
    pub scheduler_started: std::sync::atomic::AtomicBool,
}
#[async_trait]
impl EventHandler for Handler {
    async fn ready(&self, ctx: Context, ready: Ready) {
        tracing::info!(bot_id = %ready.user.id, "Connected to Discord");
        if !self
            .scheduler_started
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            tokio::spawn(crate::github::refresh_loop(self.app.repository.clone()));
            tokio::spawn(scheduler(self.app.clone(), ctx));
        }
    }

    async fn interaction_create(&self, ctx: Context, interaction: Interaction) {
        match interaction {
            Interaction::Command(command) => {
                let ephemeral = matches!(
                    command.data.name.as_str(),
                    "setup" | "recap" | "activity" | "rules"
                ) || boolean(&command, "private") == Some(true);
                if let Err(error) = command
                    .create_response(
                        &ctx.http,
                        CreateInteractionResponse::Defer(
                            CreateInteractionResponseMessage::new().ephemeral(ephemeral),
                        ),
                    )
                    .await
                {
                    tracing::error!(%error, "Cannot acknowledge command");
                    return;
                }
                let result: Result<()> = match self.app.command(&ctx.http, &command).await {
                    Ok(reply) => reply.edit(&ctx.http, &command.token).await,
                    Err(error) => {
                        tracing::warn!(command = %command.data.name, %error, "Command failed");
                        command
                            .edit_response(
                                &ctx.http,
                                EditInteractionResponse::new()
                                    .content(error.to_string())
                                    .allowed_mentions(no_mentions()),
                            )
                            .await
                            .map(|_| ())
                            .map_err(Into::into)
                    }
                };
                if let Err(error) = result {
                    tracing::error!(%error, "Cannot deliver command response");
                }
            }
            Interaction::Component(component) => {
                let mut acknowledged = false;
                if let Err(error) = self
                    .app
                    .component(&ctx, &component, &mut acknowledged)
                    .await
                {
                    tracing::warn!(%error, "Leaderboard control failed");
                    if acknowledged {
                        let _ = component
                            .create_followup(
                                &ctx.http,
                                CreateInteractionResponseFollowup::new()
                                    .content(error.to_string())
                                    .ephemeral(true)
                                    .allowed_mentions(no_mentions()),
                            )
                            .await;
                    } else {
                        let _ = component
                            .create_response(
                                &ctx.http,
                                CreateInteractionResponse::Message(
                                    CreateInteractionResponseMessage::new()
                                        .content(error.to_string())
                                        .ephemeral(true)
                                        .allowed_mentions(no_mentions()),
                                ),
                            )
                            .await;
                    }
                }
            }
            Interaction::Modal(modal) if modal.data.custom_id.starts_with("rf1:") => {
                if let Err(error) = modal
                    .create_response(
                        &ctx.http,
                        CreateInteractionResponse::Defer(
                            CreateInteractionResponseMessage::new().ephemeral(true),
                        ),
                    )
                    .await
                {
                    tracing::error!(%error, "Cannot acknowledge member search");
                    return;
                }
                let result = match self.app.member_search(&modal).await {
                    Ok(reply) => reply.edit(&ctx.http, &modal.token).await,
                    Err(error) => modal
                        .edit_response(
                            &ctx.http,
                            EditInteractionResponse::new()
                                .content(error.to_string())
                                .allowed_mentions(no_mentions()),
                        )
                        .await
                        .map(|_| ())
                        .map_err(Into::into),
                };
                if let Err(error) = result {
                    tracing::error!(%error, "Cannot deliver member search");
                }
            }
            _ => (),
        }
    }
}

fn period_option(name: &str) -> CreateCommandOption {
    CreateCommandOption::new(
        CommandOptionType::String,
        name,
        "this-month, last-month, all-time, or YYYY-MM",
    )
    .min_length(3)
    .max_length(12)
}
fn member_option() -> CreateCommandOption {
    CreateCommandOption::new(
        CommandOptionType::User,
        "member",
        "Member to inspect; defaults to you",
    )
}
fn private_option() -> CreateCommandOption {
    CreateCommandOption::new(
        CommandOptionType::Boolean,
        "private",
        "Show the response only to you",
    )
}

pub fn commands() -> Vec<CreateCommand> {
    let mut metric = CreateCommandOption::new(
        CommandOptionType::String,
        "metric",
        "Activity to rank; defaults to messages",
    );
    for m in Metric::ALL {
        metric = metric.add_string_choice(m.label(), m.key());
    }
    vec![
        CreateCommand::new("leaderboard")
            .description("Browse the clan activity standings")
            .dm_permission(false)
            .add_option(metric)
            .add_option(period_option("period"))
            .add_option(private_option()),
        CreateCommand::new("rank")
            .description("View a member’s activity and rank")
            .dm_permission(false)
            .add_option(member_option())
            .add_option(period_option("period"))
            .add_option(private_option()),
        CreateCommand::new("activity")
            .description("Compare a member’s month with the previous month")
            .dm_permission(false)
            .add_option(member_option())
            .add_option(period_option("month")),
        CreateCommand::new("rules")
            .description("How activity standings and updates work")
            .dm_permission(false),
        CreateCommand::new("setup")
            .description("Staff: configure monthly recaps or inspect bot settings")
            .dm_permission(false)
            .default_member_permissions(Permissions::MANAGE_GUILD)
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Channel,
                    "recap_channel",
                    "Channel for published recaps",
                )
                .channel_types(vec![ChannelType::Text, ChannelType::News]),
            )
            .add_option(CreateCommandOption::new(
                CommandOptionType::Boolean,
                "auto_recap",
                "Enable automatic monthly recaps",
            ))
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "clear_pending",
                    "Recovery: clear an unsent pending month (YYYY-MM)",
                )
                .min_length(7)
                .max_length(7),
            )
            .add_option(CreateCommandOption::new(
                CommandOptionType::Boolean,
                "confirm_no_post",
                "Confirm you inspected the channel and no recap was posted",
            )),
        CreateCommand::new("recap")
            .description("Staff: preview or publish a monthly clan recap")
            .dm_permission(false)
            .default_member_permissions(Permissions::MANAGE_GUILD)
            .add_option(period_option("month"))
            .add_option(CreateCommandOption::new(
                CommandOptionType::Boolean,
                "publish",
                "Publish to the configured channel; defaults to private preview",
            )),
    ]
}

#[derive(Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Watermark {
    pub complete_through: NaiveDate,
    pub sha256: String,
}
pub async fn read_watermark(path: &std::path::Path) -> Result<Watermark> {
    let bytes = tokio::fs::read(path)
        .await
        .context("Completeness watermark missing")?;
    let watermark: Watermark =
        serde_json::from_slice(&bytes).context("Invalid completeness watermark")?;
    ensure!(
        watermark.complete_through <= Utc::now().date_naive(),
        "Completeness watermark cannot be in the future."
    );
    ensure!(
        watermark.sha256.len() == 64 && watermark.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
        "Watermark must include the export SHA-256."
    );
    Ok(watermark)
}

pub fn recap_due(
    now: DateTime<Utc>,
    settings: &crate::state::GuildState,
    complete_through: NaiveDate,
) -> Option<Month> {
    if !settings.auto_recap
        || settings.recap_channel.is_none()
        || (now.day() == 1 && now.hour() < 6)
    {
        return None;
    }
    let current = Month(now.date_naive().with_day(1)?);
    let previous = current.previous();
    // Enabling mid-month starts with that month's recap, never retroactively posts earlier months.
    if settings.enabled_at? >= current.0.and_hms_opt(0, 0, 0)?.and_utc() {
        return None;
    }
    if complete_through < current.0.pred_opt()? || settings.deliveries.contains_key(&previous) {
        return None;
    }
    Some(previous)
}

pub async fn scheduler(app: Arc<App>, ctx: Context) {
    let mut ticker = tokio::time::interval(Duration::from_secs(60));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        let settings = app.state.settings().await;
        if !settings.auto_recap {
            continue;
        }
        let watermark = match read_watermark(&app.watermark_path).await {
            Ok(date) => date,
            Err(error) => {
                tracing::warn!(%error, "Automatic recap waiting for completeness watermark");
                continue;
            }
        };
        let Some(month) = recap_due(Utc::now(), &settings, watermark.complete_through) else {
            continue;
        };
        let result: Result<()> = async {
            let snapshot = app.repository.snapshot().await?;
            anyhow::ensure!(!snapshot.is_stale(), "Automatic recap waits for a successful source refresh.");
            ensure!(snapshot.fingerprint.eq_ignore_ascii_case(&watermark.sha256), "Export changed since its completeness watermark; publish a new watermark after validating the export.");
            let embed = render::recap(&snapshot, month)?;
            app.publish(&ctx.http, month, settings.recap_channel.unwrap(), embed, settings.enabled_at).await
        }.await;
        match result {
            Ok(()) => tracing::info!(%month, "Monthly recap published"),
            Err(error) => {
                tracing::error!(%month, %error, "Monthly recap failed; check /setup for pending delivery")
            }
        }
    }
}

#[cfg(test)]
#[path = "discord_tests.rs"]
mod tests;
