//! Sets OBS up for a room, and puts back what the player had before.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::obs::{self, Client, Setup, DATE_FORMAT, FRACTIONAL_FPS, SPLIT_MINUTES};
use crate::source_record::Filter;
use crate::wire::Video;

/// Where a setting lives. Only the open profile and scene collection can be changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Target {
    Setting { profile: String, category: String, name: String },
    Filter { collection: String, source: String, filter: String },
}

/// Something `Client::fix` changed. Null stands for a setting that wasn't there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    target: Target,
    before: Value,
    after: Value,
}

/// Calls `pick` for each part of a group of settings, or once for a single one.
fn each_part(parts: &Value, pick: impl Fn(&dyn Fn(&Value) -> Value) -> Value) -> Value {
    let Some(parts) = parts.as_object() else { return pick(&Value::clone) };
    parts.keys().map(|key| (key.clone(), pick(&|v: &Value| v[key].clone()))).collect()
}

/// Fixing twice must not mistake the first fix for the player's own settings.
fn remember(changes: &mut Vec<Change>, target: Target, before: Value, after: Value) {
    let known = changes.iter().position(|c| c.target == target).map(|i| changes.remove(i));
    let before = match known {
        Some(known) => each_part(&after, |part| {
            let untouched = part(&before) == part(&known.after);
            part(if untouched { &known.before } else { &before })
        }),
        None => each_part(&after, |part| part(&before)),
    };
    if before != after {
        changes.push(Change { target, before, after });
    }
}

impl Change {
    /// What to go back to, keeping whatever the player changed since.
    fn undone(&self, current: &Value) -> Value {
        each_part(&self.after, |part| {
            let untouched = part(current) == part(&self.after);
            part(if untouched { &self.before } else { current })
        })
    }
}

/// For when no room is open. Dropping the events would close the connection.
pub async fn connect() -> Result<(Client, obs::Events)> {
    let Setup::Ready(access) = tokio::task::spawn_blocking(obs::prepare).await?? else {
        bail!("Open OBS first.");
    };
    obs::connect(&access).await.context("Open OBS first.")
}

impl Client {
    async fn profile(&self) -> Result<String> {
        let reply = self.call("GetProfileList", Value::Null).await?;
        Ok(reply["currentProfileName"].as_str().context("OBS sent no profile")?.into())
    }

    async fn collection(&self) -> Result<String> {
        let reply = self.call("GetSceneCollectionList", Value::Null).await?;
        let name = reply["currentSceneCollectionName"].as_str();
        Ok(name.context("OBS sent no scene collection")?.into())
    }

    async fn refuse_while_recording(&self, filters: &[Filter]) -> Result<()> {
        let status = self.call("GetRecordStatus", Value::Null).await?;
        if status["outputActive"] == true {
            bail!("Stop recording first.");
        }
        if self.source_recording(filters).await?.is_some() {
            bail!("Stop the Source Record filter's recording first.");
        }
        Ok(())
    }

    /// Applies the recording settings everyone needs, and matches the host. `changes` is right
    /// even if this fails halfway.
    pub async fn fix(
        &self,
        host: Option<Video>,
        player: &str,
        changes: &mut Vec<Change>,
    ) -> Result<()> {
        let filters = self.source_record_filters().await?;
        self.refuse_while_recording(&filters).await?;
        let collection = self.collection().await?;
        for filter in &filters {
            let wanted = Filter::wanted(player);
            self.set_filter(&filter.source, &filter.name, &wanted, true).await?;
            let target = Target::Filter {
                collection: collection.clone(),
                source: filter.source.clone(),
                filter: filter.name.clone(),
            };
            remember(changes, target, filter.settings.clone(), wanted);
        }

        let profile = self.profile().await?;
        let format = obs::file_name_format(player);
        self.change(&profile, "Output", "FilenameFormatting", &format, changes).await?;
        let section = self.section().await?;
        self.change(&profile, section, "RecFormat2", "hybrid_mp4", changes).await?;
        if section == "AdvOut" {
            let minutes = SPLIT_MINUTES.to_string();
            self.change(&profile, section, "RecSplitFile", "true", changes).await?;
            self.change(&profile, section, "RecSplitFileType", "Time", changes).await?;
            self.change(&profile, section, "RecSplitFileTime", &minutes, changes).await?;
        }

        let screen = self.planned(&self.video().await?).await?;
        let Some((size, rate, own_size)) = screen.fixed(host, filters.iter().any(|f| f.armed))
        else {
            return Ok(());
        };
        if own_size {
            self.change(&profile, "AdvOut", "RecRescaleFilter", "0", changes).await?;
        }
        // Not with SetVideoSettings: it leaves OBS's virtual camera pointing at freed memory, and
        // then GetOutputList can crash OBS. These wait for a restart instead.
        for (name, value) in [
            ("OutputCX", size.0),
            ("OutputCY", size.1),
            ("FPSType", FRACTIONAL_FPS),
            ("FPSNum", rate.0),
            ("FPSDen", rate.1),
        ] {
            self.change(&profile, "Video", name, &value.to_string(), changes).await?;
        }
        Ok(())
    }

    async fn change(
        &self,
        profile: &str,
        category: &str,
        name: &str,
        value: &str,
        changes: &mut Vec<Change>,
    ) -> Result<()> {
        let mut before = self.raw_setting(category, name).await?;
        let target = Target::Setting {
            profile: profile.into(),
            category: category.into(),
            name: name.into(),
        };
        // The app may have added the player's name by itself before anyone pressed Fix.
        let known = changes.iter().any(|c| c.target == target);
        if name == "FilenameFormatting" && before == value && !known {
            before = DATE_FORMAT.into();
        }
        self.set(category, name, value).await?;
        remember(changes, target, before, value.into());
        Ok(())
    }

    /// Puts back what `fix` changed. Whatever couldn't be put back stays in `changes`.
    pub async fn revert(&self, changes: &mut Vec<Change>) -> Result<()> {
        self.refuse_while_recording(&self.source_record_filters().await?).await?;
        let (profile, collection) = (self.profile().await?, self.collection().await?);
        let mut problem = None;
        for change in std::mem::take(changes) {
            let elsewhere = match &change.target {
                Target::Setting { profile: p, .. } => {
                    (*p != profile).then(|| format!("Switch OBS to the profile \"{p}\""))
                }
                Target::Filter { collection: c, .. } => (*c != collection)
                    .then(|| format!("Switch OBS to the scene collection \"{c}\"")),
            };
            let failed = match elsewhere {
                Some(switch) => Some(format!("{switch} to put back the settings you had there.")),
                None => self.undo(&change).await.err().map(|e| format!("{e:#}")),
            };
            if let Some(failed) = failed {
                problem.get_or_insert(failed);
                changes.push(change);
            }
        }
        problem.map_or(Ok(()), |problem| bail!(problem))
    }

    async fn undo(&self, change: &Change) -> Result<()> {
        match &change.target {
            Target::Setting { category, name, .. } => {
                let value = change.undone(&self.raw_setting(category, name).await?);
                self.set_raw(category, name, value).await
            }
            Target::Filter { source, filter, .. } => {
                let Some(mut settings) = self.filter_settings(source, filter).await? else {
                    return Ok(());
                };
                let undone = change.undone(&settings);
                let all = settings.as_object_mut().context("OBS sent no filter settings")?;
                for (key, value) in undone.as_object().into_iter().flatten() {
                    if value.is_null() {
                        all.remove(key);
                    } else {
                        all.insert(key.clone(), value.clone());
                    }
                }
                // Only replacing them all can take one away.
                self.set_filter(source, filter, &settings, false).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn split() -> Target {
        let text = String::from;
        Target::Setting { profile: text("A"), category: text("AdvOut"), name: text("RecSplitFile") }
    }

    #[test]
    fn fixing_twice_keeps_the_players_own_settings() {
        let mut changes = Vec::new();
        remember(&mut changes, split(), Value::Null, "true".into());
        remember(&mut changes, split(), "true".into(), "true".into());
        assert_eq!(changes[0].undone(&"true".into()), Value::Null);
        // Changed by hand in between, so that is what they want now.
        remember(&mut changes, split(), "false".into(), "true".into());
        assert_eq!(changes[0].undone(&"true".into()), "false");
        assert_eq!(changes.len(), 1);
    }

    #[test]
    fn nothing_to_put_back_if_nothing_changed() {
        let mut changes = Vec::new();
        remember(&mut changes, split(), "true".into(), "true".into());
        assert!(changes.is_empty());
    }

    #[test]
    fn changes_made_after_the_fix_stay() {
        let mut changes = Vec::new();
        let target = Target::Filter {
            collection: "A".into(),
            source: "Game".into(),
            filter: "Record".into(),
        };
        let before = json!({ "path": "/videos", "max_time_sec": 60 });
        let after = json!({ "max_time_sec": 4500, "split_file": true, "rec_format": "hybrid_mp4" });
        remember(&mut changes, target, before, after);
        let now = json!({
            "path": "/new", "max_time_sec": 4500, "split_file": true, "rec_format": "mkv",
        });
        let undone = json!({ "max_time_sec": 60, "split_file": null, "rec_format": "mkv" });
        assert_eq!(changes[0].undone(&now), undone);
    }
}
