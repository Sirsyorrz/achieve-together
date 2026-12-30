//! The Source Record plugin, which records one source of a scene apart from OBS's own recording.
//! It sends no events, so its output and its folder have to be watched.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::naming;
use crate::obs::{Client, NoAnswer, Running, DATE_FORMAT, SPLIT_MINUTES};

const FILTER_KIND: &str = "source_record_filter";
const VENDOR: &str = "source-record";
/// Told apart from OBS's own recording, which can be in the same folder.
const NAME_SUFFIX: &str = "gameplay";

#[derive(Debug, Clone, PartialEq)]
pub struct Filter {
    pub source: String,
    pub name: String,
    /// Turned on and set to record. Some people start recording by changing that.
    pub armed: bool,
    /// Without the ones left at their default.
    pub settings: Value,
}

/// What a filter is recording right now.
#[derive(Debug, Clone, PartialEq)]
pub struct Active {
    pub source: String,
    pub running: Running,
    pub size: Option<(u32, u32)>,
}

pub fn file_prefix(player: &str) -> String {
    format!("{} {NAME_SUFFIX}", naming::safe(player)).trim().to_string()
}

impl Filter {
    pub fn wanted(player: &str) -> Value {
        json!({
            "rec_format": "hybrid_mp4",
            "split_file": true,
            "max_time_sec": SPLIT_MINUTES * 60,
            "max_size_mb": 0,
            "filename_formatting": format!("{} {DATE_FORMAT}", file_prefix(player)),
        })
    }

    pub fn is_set_up(&self, player: &str) -> bool {
        let wanted = Self::wanted(player);
        let same = |(key, value): (&String, &Value)| {
            // Not in the settings at all until someone changes it.
            self.settings[key] == *value || (key == "max_size_mb" && self.settings[key].is_null())
        };
        wanted.as_object().is_some_and(|w| w.iter().all(same))
    }

    /// Records through FFmpeg, which can't split or have chapter markers.
    pub fn is_custom(&self) -> bool {
        self.settings["custom_ffmpeg_output"] == true
    }

    pub fn folder(&self) -> Option<&str> {
        self.settings["path"].as_str()
    }
}

impl Client {
    pub async fn source_record_filters(&self) -> Result<Vec<Filter>> {
        let kinds = self.call("GetSourceFilterKindList", Value::Null).await?;
        let installed = kinds["sourceFilterKinds"]
            .as_array()
            .is_some_and(|kinds| kinds.iter().any(|kind| kind == FILTER_KIND));
        if !installed {
            return Ok(Vec::new());
        }
        let mut sources = BTreeSet::new();
        for (request, list, name) in [
            ("GetInputList", "inputs", "/inputName"),
            ("GetSceneList", "scenes", "/sceneName"),
            ("GetGroupList", "groups", ""),
        ] {
            let reply = self.call(request, Value::Null).await?;
            let found = reply[list].as_array().into_iter().flatten();
            sources.extend(found.filter_map(|s| Some(s.pointer(name)?.as_str()?.to_string())));
        }
        let mut filters = Vec::new();
        for source in sources {
            let request = json!({ "sourceName": source });
            // Someone may have just deleted the source.
            let reply = match self.call("GetSourceFilterList", request).await {
                Err(e) if !e.is::<NoAnswer>() => continue,
                reply => reply?,
            };
            for filter in reply["filters"].as_array().into_iter().flatten() {
                let settings = &filter["filterSettings"];
                let records = settings["record_mode"].as_i64().unwrap_or(0) != 0;
                if filter["filterKind"] == FILTER_KIND {
                    filters.push(Filter {
                        source: source.clone(),
                        name: filter["filterName"].as_str().unwrap_or_default().into(),
                        armed: filter["filterEnabled"] == true && records,
                        settings: settings.clone(),
                    });
                }
            }
        }
        Ok(filters)
    }

    /// The first of these filters that is recording.
    pub async fn source_recording(&self, filters: &[Filter]) -> Result<Option<Active>> {
        if filters.is_empty() {
            return Ok(None);
        }
        let reply = self.call("GetOutputList", Value::Null).await?;
        let outputs = reply["outputs"].as_array().cloned().unwrap_or_default();
        // The plugin's replay buffer and stream are named after the filter too.
        let records = |o: &Value| {
            let kinds = ["mp4_output", "mov_output", "ffmpeg_muxer", "ffmpeg_output"];
            o["outputActive"] == true && kinds.iter().any(|kind| o["outputKind"] == *kind)
        };
        let found = filters.iter().find_map(|filter| {
            let output = outputs.iter().find(|o| records(o) && o["outputName"] == *filter.name)?;
            Some((filter, output))
        });
        let Some((filter, output)) = found else { return Ok(None) };
        let name = json!({ "outputName": filter.name });
        let settings = self.call("GetOutputSettings", name.clone()).await?;
        let path = settings["outputSettings"]["path"].as_str().context("no recording path")?;
        let status = self.call("GetOutputStatus", name).await?;
        let elapsed_ms = status["outputDuration"].as_f64().unwrap_or(0.0) as i64;
        let number = |key: &str| output[key].as_u64().filter(|&n| n > 0).map(|n| n as u32);
        Ok(Some(Active {
            source: filter.source.clone(),
            running: Running { path: path.into(), elapsed_ms },
            size: number("outputWidth").zip(number("outputHeight")),
        }))
    }

    pub async fn split_source(&self, source: &str) -> Result<()> {
        self.ask_source_record("record_split", json!({ "source": source })).await
    }

    pub async fn add_source_chapter(&self, source: &str, name: &str) -> Result<()> {
        let data = json!({ "source": source, "chapter_name": name });
        self.ask_source_record("record_add_chapter", data).await
    }

    async fn ask_source_record(&self, request: &str, data: Value) -> Result<()> {
        let call = json!({ "vendorName": VENDOR, "requestType": request, "requestData": data });
        let reply = self.call("CallVendorRequest", call).await?;
        if reply["responseData"]["success"] != true {
            let error = reply["responseData"]["error"].as_str().unwrap_or("request failed");
            bail!("Source Record: {error} ({request})");
        }
        Ok(())
    }

    /// Nothing if someone deleted the filter.
    pub async fn filter_settings(&self, source: &str, filter: &str) -> Result<Option<Value>> {
        let request = json!({ "sourceName": source, "filterName": filter });
        match self.call("GetSourceFilter", request).await {
            Err(e) if !e.is::<NoAnswer>() => Ok(None),
            reply => Ok(Some(reply?["filterSettings"].take())),
        }
    }

    /// `add` keeps the settings that aren't mentioned.
    pub async fn set_filter(
        &self,
        source: &str,
        filter: &str,
        settings: &Value,
        add: bool,
    ) -> Result<()> {
        let data = json!({
            "sourceName": source, "filterName": filter, "filterSettings": settings, "overlay": add,
        });
        self.call("SetSourceFilterSettings", data).await?;
        Ok(())
    }
}

/// Notices when the plugin goes on in a new file.
#[derive(Debug)]
pub struct Watch {
    folder: PathBuf,
    prefix: String,
    seen: BTreeSet<PathBuf>,
}

impl Watch {
    pub fn new(first: &Path, player: &str) -> Self {
        let folder = first.parent().unwrap_or(Path::new("")).to_path_buf();
        let mut watch = Self { folder, prefix: file_prefix(player), seen: BTreeSet::new() };
        watch.new_files();
        watch
    }

    /// Files that appeared since the last call, oldest first.
    pub fn new_files(&mut self) -> Vec<PathBuf> {
        let entries = std::fs::read_dir(&self.folder).into_iter().flatten().flatten();
        let mut new: Vec<_> = entries
            .map(|e| e.path())
            .filter(|p| naming::is_named(p, &self.prefix) && !self.seen.contains(p))
            .collect();
        // Their names end with the time.
        new.sort();
        self.seen.extend(new.iter().cloned());
        new
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_up() {
        let mut settings = Filter::wanted("Sam");
        settings["path"] = "/videos".into();
        let mut filter =
            Filter { source: "Game".into(), name: "Source Record".into(), armed: false, settings };
        assert!(filter.is_set_up("Sam"));
        assert!(!filter.is_set_up("Kim"));
        filter.settings["max_size_mb"].take();
        assert!(filter.is_set_up("Sam"));
        filter.settings["split_file"].take();
        assert!(!filter.is_set_up("Sam"));
    }

    #[test]
    fn notices_only_its_own_new_files() {
        let folder = std::env::temp_dir().join(format!("watch-{}", crate::random_hex(6)));
        std::fs::create_dir_all(&folder).unwrap();
        let file = |name: &str| {
            let path = folder.join(name);
            std::fs::write(&path, "").unwrap();
            path
        };
        let first = file("Sam gameplay 2026-01-02 03-04-05.mp4");
        let mut watch = Watch::new(&first, "Sam");
        file("Sam 2026-01-02 04-03-05.mp4");
        file("Sam Card Shop hour 01.mp4");
        // The plugin puts underscores in every name but the first.
        let next = file("Sam_gameplay_2026-01-02_04-03-05.mp4");
        assert_eq!(watch.new_files(), [next]);
        assert!(watch.new_files().is_empty());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
