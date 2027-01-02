//! `ruum app events ...`: the events that an app receives (card R-6d1): which were not delivered and why,
//! and a person sends them again. The content of an event is in none of the answers.

use super::{parse_time_arg, sanitize_log_text};
use crate::client::encode_id_segment;
use crate::{Ctx, s};
use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};
use time::OffsetDateTime;

#[derive(Subcommand, Debug)]
pub enum EventsCommand {
    /// The subscriptions of the app: how many events wait or failed, and why (needs edit).
    Subscriptions {
        /// The app path (/Projects/planner) or node ID.
        app: String,
    },
    /// The deliveries of one subscription, the newest first (needs edit).
    Deliveries {
        /// The app path (/Projects/planner) or node ID.
        app: String,
        /// The ID of the subscription.
        subscription: String,
        #[arg(long, value_enum)]
        state: Option<StateArg>,
        /// Deliveries per page.
        #[arg(long, default_value_t = 100)]
        limit: u32,
        /// Continue from the `next cursor` of an earlier call.
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Send dead letters again (people only, needs manage): the app handles the event once more.
    Redeliver {
        #[command(flatten)]
        letters: LettersArg,
    },
    /// Send the events of a time range again that the app got before (people only, needs manage).
    Replay {
        /// The app path (/Projects/planner) or node ID.
        app: String,
        /// The ID of the subscription.
        subscription: String,
        /// The start: RFC 3339 timestamp or duration (for example 15m, 1h, 7d).
        #[arg(long)]
        from: String,
        /// The end, in the same form (default: now).
        #[arg(long)]
        to: Option<String>,
        /// Only count the events.
        #[arg(long)]
        dry_run: bool,
        /// Do not ask (needed in scripts).
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Delete dead letters without sending them (people only, needs manage).
    Discard {
        #[command(flatten)]
        letters: LettersArg,
    },
}

#[derive(Args, Debug)]
pub struct LettersArg {
    /// The app path (/Projects/planner) or node ID.
    app: String,
    /// The ID of the subscription.
    subscription: String,
    /// The ID of a delivery with the state `dead`; can be given more than once.
    #[arg(
        long = "delivery",
        value_name = "ID",
        required_unless_present = "all",
        conflicts_with = "all"
    )]
    deliveries: Vec<String>,
    /// All dead letters of the subscription, at most 1000 in one call.
    #[arg(long)]
    all: bool,
    /// Do not ask (needed in scripts).
    #[arg(short = 'y', long)]
    yes: bool,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum StateArg {
    Waiting,
    Delivering,
    Delivered,
    Dead,
}

impl StateArg {
    fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Delivering => "delivering",
            Self::Delivered => "delivered",
            Self::Dead => "dead",
        }
    }
}

fn of_subscription(app: &str, subscription: &str, rest: &str) -> Result<String> {
    let sub = encode_id_segment(subscription, "subscription ID")?;
    Ok(format!("/v1/apps/{app}/event-subscriptions/{sub}/{rest}"))
}

/// A field from the server as text for the terminal.
fn text(v: &Value, key: &str) -> String {
    sanitize_log_text(&s(v, key))
}

fn subscription_line(v: &Value) -> String {
    let mut line = format!(
        "{}  {:<6}  {} {}  waiting {}  dead {}",
        text(v, "id"),
        text(v, "state"),
        text(v, "binding"),
        text(v, "topic"),
        v["waiting"],
        v["dead"]
    );
    let reasons = v["dead_reasons"].as_object().into_iter().flatten();
    let reasons: Vec<String> = reasons
        .map(|(reason, n)| format!("{} {n}", sanitize_log_text(reason)))
        .collect();
    if !reasons.is_empty() {
        line.push_str(&format!(" ({})", reasons.join(", ")));
    }
    for (key, name) in [("oldest_waiting_at", "since"), ("paused_until", "until")] {
        if v[key].is_string() {
            line.push_str(&format!("  {name} {}", text(v, key)));
        }
    }
    line
}

fn delivery_line(v: &Value) -> String {
    let mut line = format!(
        "{}  {}  {:<10}  {}  event {}  attempts {}",
        text(v, "event_at"),
        text(v, "id"),
        text(v, "state"),
        text(v, "topic"),
        text(v, "event_id"),
        v["attempts"]
    );
    for (key, name) in [
        ("reason", "reason"),
        ("last_status", "status"),
        ("next_try_at", "next"),
    ] {
        if !v[key].is_null() {
            line.push_str(&format!("  {name} {}", text(v, key)));
        }
    }
    if v["replay"] == true {
        line.push_str("  replay");
    }
    line
}

impl Ctx<'_> {
    pub(super) async fn app_events(&mut self, cmd: EventsCommand) -> Result<()> {
        match cmd {
            EventsCommand::Subscriptions { app } => {
                let app = self.resolve_app(&app).await?;
                let path = format!("/v1/apps/{}/event-subscriptions", app.id);
                let items = self.c.all_pages(&path, &[]).await?;
                if self.json {
                    return self.print_json(&json!({ "items": items }));
                }
                if items.is_empty() {
                    writeln!(self.out, "no event subscriptions")?;
                }
                for v in &items {
                    writeln!(self.out, "{}", subscription_line(v))?;
                }
                Ok(())
            }
            EventsCommand::Deliveries {
                app,
                subscription,
                state,
                limit,
                cursor,
            } => {
                let app = self.resolve_app(&app).await?;
                let mut q = vec![("limit", limit.to_string())];
                q.extend(state.map(|s| ("state", s.as_str().to_owned())));
                q.extend(cursor.map(|c| ("cursor", c)));
                let path = of_subscription(&app.id, &subscription, "deliveries")?;
                let page = self.c.get(&path, &q).await?;
                if self.json {
                    return self.print_json(&page);
                }
                let items = page["items"].as_array().cloned().unwrap_or_default();
                if items.is_empty() {
                    writeln!(self.out, "no deliveries")?;
                }
                for v in &items {
                    writeln!(self.out, "{}", delivery_line(v))?;
                }
                if let Some(cursor) = page["next_cursor"].as_str() {
                    writeln!(self.out, "more deliveries (next cursor {cursor})")?;
                }
                Ok(())
            }
            EventsCommand::Redeliver { letters } => {
                self.app_letters(letters, "redeliver", "send", "again")
                    .await
            }
            EventsCommand::Discard { letters } => {
                self.app_letters(letters, "discard", "delete", "for good")
                    .await
            }
            EventsCommand::Replay {
                app,
                subscription,
                from,
                to,
                dry_run,
                yes,
            } => {
                let app = self.resolve_app(&app).await?;
                let now = OffsetDateTime::now_utc();
                let from = parse_time_arg(&from, now)?;
                let to = match to {
                    Some(to) => parse_time_arg(&to, now)?,
                    None => now.format(&time::format_description::well_known::Rfc3339)?,
                };
                if !dry_run && !yes && self.c.is_person() {
                    self.confirm(
                        &format!(
                            "send the events from {from} to {to} to {} again",
                            app.display
                        ),
                        "pass --yes to send without asking, or --dry-run to only count",
                        "nothing was sent",
                    )?;
                }
                let body = json!({ "from": from, "to": to, "dry_run": dry_run });
                let path = of_subscription(&app.id, &subscription, "replay")?;
                let done = self.c.post(&path, body).await?;
                self.app_events_done(&done, if dry_run { "would send" } else { "will send" })
            }
        }
    }

    async fn app_letters(
        &mut self,
        letters: LettersArg,
        action: &str,
        verb: &str,
        how: &str,
    ) -> Result<()> {
        let app = self.resolve_app(&letters.app).await?;
        let which = if letters.all {
            "all undelivered events".to_owned()
        } else {
            format!("{} undelivered event(s)", letters.deliveries.len())
        };
        if !letters.yes && self.c.is_person() {
            self.confirm(
                &format!("{verb} {which} of {} {how}", app.display),
                &format!("pass --yes to {verb} without asking"),
                "nothing was changed",
            )?;
        }
        let body = if letters.all {
            json!({ "all": true })
        } else {
            json!({ "delivery_ids": letters.deliveries })
        };
        let path = of_subscription(&app.id, &letters.subscription, action)?;
        let done = self.c.post(&path, body).await?;
        let what = match action {
            "discard" => "deleted",
            _ => "will send",
        };
        self.app_events_done(&done, what)
    }

    fn app_events_done(&mut self, done: &Value, what: &str) -> Result<()> {
        if self.json {
            return self.print_json(done);
        }
        writeln!(self.out, "{what} {} event(s)", done["count"])?;
        if done["more"] == true {
            writeln!(self.out, "there are more: run the command again")?;
        }
        Ok(())
    }
}
