//! Safe, narrow access to Codex and Antigravity model defaults. This module
//! never returns a complete config file because it may contain settings
//! unrelated to this UI.

use crate::{
    antigravity_cli,
    runtime::{display_clean_path, ProviderKind},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use toml_edit::{value, DocumentMut, Item, Value as TomlValue};

const ROLE_KEYS: [&str; 5] = ["planner", "coder", "mobile-dev", "tester", "reviewer"];
const EFFORT_ORDER: [&str; 5] = ["minimal", "low", "medium", "high", "xhigh"];
const STATIC_AGY_MODELS: &str = "\
gemini-4-neon-high  Gemini Neon (High)
gemini-4-neon-xhigh  Gemini Neon (XHigh)
gemini-helium-low  Gemini Helium (Low)
gemini-helium-medium  Gemini Helium (Medium)
gemini-helium-high  Gemini Helium (High)
gemini-4-carbon-high  Gemini Carbon (High)
gemini-4-hydrogen-high  Gemini Hydrogen (High)
gemini-4-argon-high  Gemini Argon (High)
gemini-pro-orchestrator-neon  Orchestrator (Neon)
gemini-pro-orchestrator  Orchestrator
";

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    pub efforts: Vec<String>,
    pub default_effort: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleModelSetting {
    pub key: String,
    pub label: String,
    pub config_path: String,
    pub model: String,
    pub effort: String,
    pub revision: String,
    pub editable: bool,
    pub warning: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSettings {
    pub provider: String,
    pub source_dir: String,
    pub catalog_source: String,
    pub catalog_fetched_at: String,
    pub warning: String,
    pub models: Vec<ModelOption>,
    pub roles: Vec<RoleModelSetting>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveModelResult {
    pub settings: ModelSettings,
    pub backup_path: String,
    pub changed: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AntigravityRoleEntry {
    #[serde(default)]
    model: String,
    #[serde(default)]
    effort: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AntigravityRolesFile {
    #[serde(default = "default_roles_schema_version")]
    schema_version: u32,
    #[serde(default)]
    roles: BTreeMap<String, AntigravityRoleEntry>,
}

fn default_roles_schema_version() -> u32 {
    1
}

impl Default for AntigravityRolesFile {
    fn default() -> Self {
        Self {
            schema_version: 1,
            roles: BTreeMap::new(),
        }
    }
}

/// The service is held behind a Tauri mutex, serializing conflict checks and writes.
pub struct SettingsService {
    codex_home: Option<PathBuf>,
    codex_home_display: String,
    antigravity_cli_dir: PathBuf,
    antigravity_roles_path: PathBuf,
    probe_agy_cli: bool,
    agy_catalog_cache: Mutex<Option<(Vec<ModelOption>, String)>>,
}

impl SettingsService {
    /// Never fails on startup, even when `~/.codex` or `~/.gemini` does not exist yet.
    pub fn new_lenient() -> Self {
        let codex_candidate = default_codex_home().unwrap_or_else(|| PathBuf::from(".codex"));
        let agy_dir = default_antigravity_cli_dir();
        let roles_path = default_antigravity_roles_path();
        let mut service = Self::with_paths(codex_candidate, agy_dir, roles_path);
        service.probe_agy_cli = true;
        service
    }

    pub fn with_paths(
        codex_home: PathBuf,
        antigravity_cli_dir: PathBuf,
        antigravity_roles_path: PathBuf,
    ) -> Self {
        let codex_home_display = display_clean_path(&codex_home);
        let resolved_codex = if codex_home.is_dir() {
            fs::canonicalize(&codex_home).ok()
        } else {
            None
        };
        Self {
            codex_home: resolved_codex,
            codex_home_display,
            antigravity_cli_dir,
            antigravity_roles_path,
            probe_agy_cli: false,
            agy_catalog_cache: Mutex::new(None),
        }
    }

    #[cfg(test)]
    fn with_home(home: PathBuf) -> Result<Self, String> {
        if !home.is_dir() {
            return Err(format!("Codex home is unavailable: {}", home.display()));
        }
        let canonical = fs::canonicalize(&home).map_err(|e| e.to_string())?;
        Ok(Self {
            codex_home_display: display_clean_path(&canonical),
            codex_home: Some(canonical),
            antigravity_cli_dir: default_antigravity_cli_dir(),
            antigravity_roles_path: default_antigravity_roles_path(),
            probe_agy_cli: false,
            agy_catalog_cache: Mutex::new(None),
        })
    }

    #[cfg(test)]
    pub fn get(&self) -> ModelSettings {
        self.get_for_provider(ProviderKind::Codex)
    }

    pub fn get_for_provider(&self, provider: ProviderKind) -> ModelSettings {
        match provider {
            ProviderKind::Codex => self.get_codex(),
            ProviderKind::Antigravity => self.get_antigravity(),
        }
    }

    #[cfg(test)]
    pub fn save(
        &self,
        role_key: &str,
        model: &str,
        effort: &str,
        revision: &str,
    ) -> Result<SaveModelResult, String> {
        self.save_for_provider(ProviderKind::Codex, role_key, model, effort, revision)
    }

    pub fn save_for_provider(
        &self,
        provider: ProviderKind,
        role_key: &str,
        model: &str,
        effort: &str,
        revision: &str,
    ) -> Result<SaveModelResult, String> {
        if !ROLE_KEYS.contains(&role_key) {
            return Err("Unknown agent role".into());
        }
        match provider {
            ProviderKind::Codex => self.save_codex(role_key, model, effort, revision),
            ProviderKind::Antigravity => self.save_antigravity(role_key, model, effort, revision),
        }
    }

    fn get_codex(&self) -> ModelSettings {
        let Some(codex_home) = self.codex_home.as_ref() else {
            let unavailable = format!("Codex home is unavailable: {}", self.codex_home_display);
            return ModelSettings {
                provider: ProviderKind::Codex.as_str().into(),
                source_dir: self.codex_home_display.clone(),
                catalog_source: display_clean_path(
                    &PathBuf::from(&self.codex_home_display).join("models_cache.json"),
                ),
                catalog_fetched_at: String::new(),
                warning: format!(
                    "{unavailable}. Install or run Codex CLI to initialize local configuration."
                ),
                models: vec![],
                roles: ROLE_KEYS
                    .into_iter()
                    .map(|key| RoleModelSetting {
                        key: key.into(),
                        label: role_label(key).into(),
                        config_path: String::new(),
                        model: String::new(),
                        effort: String::new(),
                        revision: String::new(),
                        editable: false,
                        warning: unavailable.clone(),
                    })
                    .collect(),
            };
        };

        let (models, fetched_at, catalog_warning) = self.read_codex_catalog(codex_home);
        let mut warning = catalog_warning;
        if !warning.is_empty() {
            warning.push(' ');
        }
        warning.push_str("The cached model list is informational and does not confirm account entitlement. Changes apply to new sessions; project and explicit overrides may take precedence.");
        ModelSettings {
            provider: ProviderKind::Codex.as_str().into(),
            source_dir: display_clean_path(codex_home),
            catalog_source: display_clean_path(&codex_home.join("models_cache.json")),
            catalog_fetched_at: fetched_at,
            warning,
            models,
            roles: ROLE_KEYS
                .into_iter()
                .map(|role| self.codex_role_setting(codex_home, role))
                .collect(),
        }
    }

    fn save_codex(
        &self,
        role_key: &str,
        model: &str,
        effort: &str,
        revision: &str,
    ) -> Result<SaveModelResult, String> {
        let codex_home = self
            .codex_home
            .as_ref()
            .ok_or_else(|| format!("Codex home is unavailable: {}", self.codex_home_display))?;
        let settings = self.get_codex();
        let current = settings.roles.iter().find(|r| r.key == role_key).unwrap();
        if !current.editable {
            return Err(if current.warning.is_empty() {
                "This role has no editable configuration".into()
            } else {
                current.warning.clone()
            });
        }
        if current.revision != revision {
            return Err(
                "Configuration changed outside this window. Reload settings before saving.".into(),
            );
        }
        if current.model == model && current.effort == effort {
            return Ok(SaveModelResult {
                settings,
                backup_path: String::new(),
                changed: false,
            });
        }
        let selected = settings
            .models
            .iter()
            .find(|m| m.id == model)
            .ok_or("That model is not in the visible cached Codex catalog")?;
        validate_effort_choice(selected, effort)?;

        let path = self.role_path(codex_home, role_key)?;
        let original = fs::read_to_string(&path)
            .map_err(|e| format!("Could not read agent configuration: {e}"))?;
        // Recheck the bytes after discovery to avoid an accidental write after an external edit.
        if revision_for(original.as_bytes()) != revision {
            return Err(
                "Configuration changed outside this window. Reload settings before saving.".into(),
            );
        }
        let mut doc = original
            .parse::<DocumentMut>()
            .map_err(|e| format!("Configuration is malformed TOML: {e}"))?;
        replace_root_string(&mut doc, "model", model);
        if effort.is_empty() {
            doc.as_table_mut().remove("model_reasoning_effort");
        } else {
            replace_root_string(&mut doc, "model_reasoning_effort", effort);
        }
        let replacement = doc.to_string();
        let backup =
            self.backup_and_replace(&path, Some(original.as_bytes()), replacement.as_bytes())?;
        Ok(SaveModelResult {
            settings: self.get_codex(),
            backup_path: backup.map(|p| display_clean_path(&p)).unwrap_or_default(),
            changed: true,
        })
    }

    fn get_antigravity(&self) -> ModelSettings {
        let (models, catalog_source) = self.read_antigravity_catalog();
        let settings_path = self.antigravity_cli_dir.join("settings.json");
        let settings_bytes = fs::read(&settings_path).ok();
        let roles_bytes = fs::read(&self.antigravity_roles_path).ok();
        let roles_file: AntigravityRolesFile = roles_bytes
            .as_deref()
            .and_then(|bytes| serde_json::from_slice(bytes).ok())
            .unwrap_or_default();
        let settings_json_model = settings_bytes
            .as_deref()
            .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
            .and_then(|val| val.get("model").and_then(Value::as_str).map(str::to_owned));

        let roles = ROLE_KEYS
            .into_iter()
            .map(|key| {
                if key == "planner" {
                    let stored = roles_file.roles.get("planner");
                    let (model, effort) = settings_json_model
                        .as_deref()
                        .and_then(|display| resolve_antigravity_display_model(display, &models))
                        .or_else(|| {
                            stored
                                .filter(|entry| !entry.model.is_empty())
                                .map(|entry| (entry.model.clone(), entry.effort.clone()))
                        })
                        .unwrap_or_default();
                    let rev = combined_revision(
                        settings_bytes.as_deref().unwrap_or(&[]),
                        roles_bytes.as_deref().unwrap_or(&[]),
                    );
                    let warning = "Planner updates Antigravity CLI settings.json (global default) and mirrors the role preference for Autopilot.".to_string();
                    RoleModelSetting {
                        key: key.into(),
                        label: role_label(key).into(),
                        config_path: display_clean_path(&settings_path),
                        model,
                        effort,
                        revision: rev,
                        editable: true,
                        warning,
                    }
                } else {
                    let stored = roles_file.roles.get(key);
                    let model = stored.map(|e| e.model.clone()).unwrap_or_default();
                    let effort = stored.map(|e| e.effort.clone()).unwrap_or_default();
                    let warning = if model.is_empty() {
                        "Stored in Agent Control Center Antigravity role defaults. Empty uses the global Antigravity default.".into()
                    } else {
                        String::new()
                    };
                    RoleModelSetting {
                        key: key.into(),
                        label: role_label(key).into(),
                        config_path: display_clean_path(&self.antigravity_roles_path),
                        model,
                        effort,
                        revision: revision_for(roles_bytes.as_deref().unwrap_or(&[])),
                        editable: true,
                        warning,
                    }
                }
            })
            .collect();

        ModelSettings {
            provider: ProviderKind::Antigravity.as_str().into(),
            source_dir: display_clean_path(&self.antigravity_cli_dir),
            catalog_source,
            catalog_fetched_at: String::new(),
            warning: "Planner writes Antigravity CLI settings.json; Coder, Mobile Dev, Tester, and Reviewer are saved as Agent Control Center Autopilot role overrides. Orchestrator models do not take a reasoning effort level.".into(),
            models,
            roles,
        }
    }

    fn save_antigravity(
        &self,
        role_key: &str,
        model: &str,
        effort: &str,
        revision: &str,
    ) -> Result<SaveModelResult, String> {
        let settings = self.get_antigravity();
        let current = settings.roles.iter().find(|r| r.key == role_key).unwrap();
        if current.revision != revision {
            return Err(
                "Configuration changed outside this window. Reload settings before saving.".into(),
            );
        }
        if current.model == model && current.effort == effort {
            return Ok(SaveModelResult {
                settings,
                backup_path: String::new(),
                changed: false,
            });
        }
        let selected = settings
            .models
            .iter()
            .find(|m| m.id == model)
            .ok_or("That model is not in the Antigravity model catalog")?;
        validate_effort_choice(selected, effort)?;

        let settings_path = self.antigravity_cli_dir.join("settings.json");
        let existing_settings_bytes = fs::read(&settings_path).ok();
        let existing_roles_bytes = fs::read(&self.antigravity_roles_path).ok();

        if role_key == "planner" {
            let live_rev = combined_revision(
                existing_settings_bytes.as_deref().unwrap_or(&[]),
                existing_roles_bytes.as_deref().unwrap_or(&[]),
            );
            if live_rev != revision {
                return Err(
                    "Configuration changed outside this window. Reload settings before saving."
                        .into(),
                );
            }
            fs::create_dir_all(&self.antigravity_cli_dir)
                .map_err(|e| format!("Could not prepare Antigravity CLI settings directory: {e}"))?;
            let mut obj = match existing_settings_bytes.as_deref() {
                Some(bytes) if !bytes.is_empty() => serde_json::from_slice::<Value>(bytes)
                    .map_err(|e| format!("Antigravity settings.json is malformed JSON: {e}"))?
                    .as_object()
                    .cloned()
                    .ok_or("Antigravity settings.json root must be a JSON object")?,
                _ => Map::new(),
            };
            let display_model = format_antigravity_display_model(selected, effort);
            obj.insert("model".into(), Value::String(display_model));
            let next_settings_bytes =
                serde_json::to_vec_pretty(&Value::Object(obj)).map_err(|e| e.to_string())?;
            let backup = self.backup_and_replace(
                &settings_path,
                existing_settings_bytes.as_deref(),
                &next_settings_bytes,
            )?;

            self.write_antigravity_role_entry(
                existing_roles_bytes.as_deref(),
                role_key,
                model,
                effort,
            )?;

            return Ok(SaveModelResult {
                settings: self.get_antigravity(),
                backup_path: backup.map(|p| display_clean_path(&p)).unwrap_or_default(),
                changed: true,
            });
        }

        // Non-planner roles write ONLY antigravity-roles.json.
        if revision_for(existing_roles_bytes.as_deref().unwrap_or(&[])) != revision {
            return Err(
                "Configuration changed outside this window. Reload settings before saving.".into(),
            );
        }
        let backup = self.write_antigravity_role_entry(
            existing_roles_bytes.as_deref(),
            role_key,
            model,
            effort,
        )?;
        Ok(SaveModelResult {
            settings: self.get_antigravity(),
            backup_path: backup.map(|p| display_clean_path(&p)).unwrap_or_default(),
            changed: true,
        })
    }

    fn write_antigravity_role_entry(
        &self,
        existing_roles_bytes: Option<&[u8]>,
        role_key: &str,
        model: &str,
        effort: &str,
    ) -> Result<Option<PathBuf>, String> {
        if let Some(parent) = self.antigravity_roles_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Could not prepare Antigravity roles directory: {e}"))?;
        }
        let mut roles_file = match existing_roles_bytes {
            Some(bytes) if !bytes.is_empty() => serde_json::from_slice::<AntigravityRolesFile>(bytes)
                .map_err(|e| format!("Antigravity roles file is malformed JSON: {e}"))?,
            _ => AntigravityRolesFile::default(),
        };
        roles_file.roles.insert(
            role_key.into(),
            AntigravityRoleEntry {
                model: model.into(),
                effort: effort.into(),
            },
        );
        let next_bytes = serde_json::to_vec_pretty(&roles_file).map_err(|e| e.to_string())?;
        self.backup_and_replace(
            &self.antigravity_roles_path,
            existing_roles_bytes,
            &next_bytes,
        )
    }

    fn read_antigravity_catalog(&self) -> (Vec<ModelOption>, String) {
        if let Ok(cache) = self.agy_catalog_cache.lock() {
            if let Some(cached) = cache.as_ref() {
                return cached.clone();
            }
        }
        if self.probe_agy_cli {
            if let Ok(bin) = antigravity_cli::discover_antigravity_binary() {
                let mut command = Command::new(&bin);
                command.arg("models");
                if let Ok(output) = crate::runtime::run_command_with_timeout(
                    &mut command,
                    std::time::Duration::from_secs(5),
                ) {
                    if output.status.success() {
                        let stdout = String::from_utf8_lossy(&output.stdout);
                        let parsed = parse_agy_models_output(&stdout);
                        if !parsed.is_empty() {
                            let res = (parsed, format!("{} models", display_clean_path(&bin)));
                            if let Ok(mut cache) = self.agy_catalog_cache.lock() {
                                *cache = Some(res.clone());
                            }
                            return res;
                        }
                    }
                }
            }
        }
        // Do not cache the static fallback so Reload picks up a newly installed `agy` binary.
        (
            parse_agy_models_output(STATIC_AGY_MODELS),
            "built-in Antigravity catalog".into(),
        )
    }

    fn read_codex_catalog(&self, codex_home: &Path) -> (Vec<ModelOption>, String, String) {
        let path = codex_home.join("models_cache.json");
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(_) => {
                return (
                    vec![],
                    String::new(),
                    "No local model catalog cache is available; model selection is disabled."
                        .into(),
                )
            }
        };
        let parsed: Value = match serde_json::from_str(&raw) {
            Ok(value) => value,
            Err(_) => {
                return (
                    vec![],
                    String::new(),
                    "The local model catalog cache is malformed; model selection is disabled."
                        .into(),
                )
            }
        };
        let models = parsed
            .get("models")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|m| {
                        if m.get("visibility").and_then(Value::as_str) != Some("list") {
                            return None;
                        }
                        let id = m.get("slug").and_then(Value::as_str)?.to_owned();
                        let efforts: Vec<String> = m
                            .get("supported_reasoning_levels")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(|level| {
                                level
                                    .get("effort")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned)
                            })
                            .collect();
                        let default_effort = if efforts.is_empty() {
                            String::new()
                        } else {
                            m.get("default_reasoning_level")
                                .and_then(|level| {
                                    level
                                        .as_str()
                                        .or_else(|| level.get("effort").and_then(Value::as_str))
                                })
                                .filter(|e| efforts.iter().any(|option| option == *e))
                                .unwrap_or(&efforts[0])
                                .to_owned()
                        };
                        Some(ModelOption {
                            label: m
                                .get("display_name")
                                .and_then(Value::as_str)
                                .unwrap_or(&id)
                                .to_owned(),
                            id,
                            efforts,
                            default_effort,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        (
            models,
            parsed
                .get("fetched_at")
                .and_then(Value::as_str)
                .unwrap_or("")
                .into(),
            String::new(),
        )
    }

    fn codex_role_setting(&self, codex_home: &Path, key: &str) -> RoleModelSetting {
        let label = role_label(key).into();
        let path = match self.role_path(codex_home, key) {
            Ok(path) => path,
            Err(warning) => {
                return RoleModelSetting {
                    key: key.into(),
                    label,
                    config_path: String::new(),
                    model: String::new(),
                    effort: String::new(),
                    revision: String::new(),
                    editable: false,
                    warning,
                }
            }
        };
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(e) => {
                return RoleModelSetting {
                    key: key.into(),
                    label,
                    config_path: display_clean_path(&path),
                    model: String::new(),
                    effort: String::new(),
                    revision: String::new(),
                    editable: false,
                    warning: format!("Could not read configuration: {e}"),
                }
            }
        };
        let doc = match raw.parse::<DocumentMut>() {
            Ok(doc) => doc,
            Err(e) => {
                return RoleModelSetting {
                    key: key.into(),
                    label,
                    config_path: display_clean_path(&path),
                    model: String::new(),
                    effort: String::new(),
                    revision: String::new(),
                    editable: false,
                    warning: format!("Configuration is malformed TOML: {e}"),
                }
            }
        };
        let model = item_string(doc.get("model"));
        let effort = item_string(doc.get("model_reasoning_effort"));
        let mut warning = if key == "planner" {
            "Planner is the global default. Project and explicit overrides can win; changes apply to new sessions.".into()
        } else {
            String::new()
        };
        if model.is_empty() || effort.is_empty() {
            if !warning.is_empty() {
                warning.push(' ');
            }
            warning.push_str("This file does not define both model and model_reasoning_effort.");
        }
        RoleModelSetting {
            key: key.into(),
            label,
            config_path: display_clean_path(&path),
            model,
            effort,
            revision: revision_for(raw.as_bytes()),
            editable: true,
            warning,
        }
    }

    fn role_path(&self, codex_home: &Path, key: &str) -> Result<PathBuf, String> {
        if key == "planner" {
            return self.checked_file(codex_home, codex_home.join("config.toml"));
        }
        let agent_dir = codex_home.join("agents");
        let entries = fs::read_dir(&agent_dir).map_err(|_| {
            format!(
                "Agent directory is unavailable: {}",
                display_clean_path(&agent_dir)
            )
        })?;
        let mut candidates = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|x| x.to_str()) != Some("toml") {
                continue;
            }
            let Ok(checked) = self.checked_file(codex_home, path) else {
                continue;
            };
            let Ok(raw) = fs::read_to_string(&checked) else {
                continue;
            };
            let Ok(doc) = raw.parse::<DocumentMut>() else {
                continue;
            };
            if item_string(doc.get("name")) == key {
                candidates.push(checked);
            }
        }
        match candidates.len() {
            1 => Ok(candidates.remove(0)),
            0 => Err(format!("No agent configuration declares name = \"{key}\".")),
            _ => Err(format!(
                "More than one agent configuration declares name = \"{key}\"."
            )),
        }
    }

    fn checked_file(&self, codex_home: &Path, candidate: PathBuf) -> Result<PathBuf, String> {
        let canonical = fs::canonicalize(&candidate)
            .map_err(|e| format!("Configuration is unavailable: {e}"))?;
        if !canonical.starts_with(codex_home) || !canonical.is_file() {
            return Err("Configuration path escapes Codex home or is not a file".into());
        }
        Ok(canonical)
    }

    fn backup_and_replace(
        &self,
        path: &Path,
        original: Option<&[u8]>,
        replacement: &[u8],
    ) -> Result<Option<PathBuf>, String> {
        let parent = path
            .parent()
            .ok_or("Configuration has no parent directory")?;
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let original_mode = existing_unix_mode(path);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let file_name = path
            .file_name()
            .and_then(|v| v.to_str())
            .unwrap_or("config");
        let backup = if let Some(original_bytes) = original {
            let backup_path = unique_file(
                parent,
                &format!("{file_name}.agent-control-center.{stamp}.bak"),
            )?;
            write_new_with_mode(&backup_path, original_bytes, original_mode)?;
            Some(backup_path)
        } else {
            None
        };
        let temp = unique_file(
            parent,
            &format!(".{file_name}.agent-control-center.{stamp}.tmp"),
        )?;
        let write_result = write_new_with_mode(&temp, replacement, original_mode)
            .and_then(|_| replace_file_atomically(&temp, path));
        if let Err(error) = write_result {
            let _ = fs::remove_file(&temp);
            return Err(format!(
                "Could not atomically replace configuration; original remains intact: {error}"
            ));
        }
        Ok(backup)
    }
}

pub fn parse_agy_models_output(stdout: &str) -> Vec<ModelOption> {
    struct Group {
        base_label: String,
        variants: Vec<(String, Option<String>)>,
    }

    let mut order: Vec<String> = Vec::new();
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();

    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('-') {
            continue;
        }
        let Some((slug, rest)) = split_slug_and_label(line) else {
            continue;
        };
        if slug.eq_ignore_ascii_case("id")
            || slug.eq_ignore_ascii_case("model")
            || !slug
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            continue;
        }
        let label = if rest.is_empty() {
            slug.to_owned()
        } else {
            rest.to_owned()
        };
        let (group_key, base_label, effort) = split_agy_effort_variant(slug, &label);
        if !groups.contains_key(&group_key) {
            order.push(group_key.clone());
            groups.insert(
                group_key.clone(),
                Group {
                    base_label,
                    variants: Vec::new(),
                },
            );
        }
        if let Some(group) = groups.get_mut(&group_key) {
            group.variants.push((slug.to_owned(), effort));
        }
    }

    let mut result = Vec::new();
    for key in order {
        let Some(group) = groups.remove(&key) else {
            continue;
        };
        let mut efforts: Vec<String> = group
            .variants
            .iter()
            .filter_map(|(_, effort)| effort.clone())
            .collect();
        efforts.sort_by_key(|e| {
            EFFORT_ORDER
                .iter()
                .position(|known| known == e)
                .unwrap_or(EFFORT_ORDER.len())
        });
        efforts.dedup();
        if efforts.is_empty() {
            let id = group
                .variants
                .first()
                .map(|(slug, _)| slug.clone())
                .unwrap_or(key);
            result.push(ModelOption {
                id,
                label: group.base_label,
                efforts: Vec::new(),
                default_effort: String::new(),
            });
        } else {
            let default_effort = ["high", "medium"]
                .into_iter()
                .find(|candidate| efforts.iter().any(|e| e == candidate))
                .map(str::to_owned)
                .unwrap_or_else(|| efforts[0].clone());
            result.push(ModelOption {
                id: key,
                label: group.base_label,
                efforts,
                default_effort,
            });
        }
    }
    result
}

fn split_slug_and_label(line: &str) -> Option<(&str, &str)> {
    let mut parts = line.splitn(2, char::is_whitespace);
    let slug = parts.next()?.trim();
    if slug.is_empty() {
        return None;
    }
    let rest = parts.next().unwrap_or("").trim();
    Some((slug, rest))
}

fn split_agy_effort_variant(slug: &str, label: &str) -> (String, String, Option<String>) {
    for effort in EFFORT_ORDER {
        let suffix = format!("-{effort}");
        if let Some(base_slug) = slug.strip_suffix(&suffix) {
            let base_label = strip_label_effort_suffix(label, effort);
            return (base_slug.to_owned(), base_label, Some(effort.to_owned()));
        }
    }
    (slug.to_owned(), label.to_owned(), None)
}

fn strip_label_effort_suffix(label: &str, effort: &str) -> String {
    let expected = format!("({})", effort_display_name(effort));
    if let Some(prefix) = label.strip_suffix(&expected) {
        return prefix.trim_end().to_owned();
    }
    let lower_label = label.to_ascii_lowercase();
    let lower_expected = format!("({effort})");
    if lower_label.ends_with(&lower_expected) && label.len() >= lower_expected.len() {
        return label[..label.len() - lower_expected.len()]
            .trim_end()
            .to_owned();
    }
    label.to_owned()
}

fn effort_display_name(effort: &str) -> &'static str {
    match effort {
        "minimal" => "Minimal",
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "XHigh",
        _ => "High",
    }
}

fn format_antigravity_display_model(option: &ModelOption, effort: &str) -> String {
    if option.efforts.is_empty() || effort.is_empty() {
        return option.label.clone();
    }
    format!("{} ({})", option.label, effort_display_name(effort))
}

fn resolve_antigravity_display_model(
    display: &str,
    catalog: &[ModelOption],
) -> Option<(String, String)> {
    let trimmed = display.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Exact ID or exact label match first (handles effortless models like "Orchestrator (Neon)").
    if let Some(opt) = catalog
        .iter()
        .find(|m| m.id == trimmed || m.label.eq_ignore_ascii_case(trimmed))
    {
        return Some((opt.id.clone(), opt.default_effort.clone()));
    }
    // Match variant slug form like "gemini-4-neon-high".
    let (base_slug, _, slug_effort) = split_agy_effort_variant(trimmed, trimmed);
    if let Some(effort) = slug_effort {
        if let Some(opt) = catalog.iter().find(|m| m.id == base_slug) {
            return Some((opt.id.clone(), effort));
        }
    }
    // Match "<Label> (<Effort>)" form.
    for effort in EFFORT_ORDER {
        let base_label = strip_label_effort_suffix(trimmed, effort);
        if base_label != trimmed {
            if let Some(opt) = catalog
                .iter()
                .find(|m| m.label.eq_ignore_ascii_case(&base_label))
            {
                return Some((opt.id.clone(), effort.to_owned()));
            }
        }
    }
    // Match slug variant like "gemini-4-neon-xhigh" -> grouped option.
    let (base_slug, _, effort) = split_agy_effort_variant(trimmed, trimmed);
    if let Some(eff) = effort {
        if let Some(opt) = catalog
            .iter()
            .find(|m| split_agy_effort_variant(&m.id, &m.label).0 == base_slug)
        {
            return Some((opt.id.clone(), eff));
        }
    }
    None
}

fn validate_effort_choice(selected: &ModelOption, effort: &str) -> Result<(), String> {
    if selected.efforts.is_empty() {
        if effort.is_empty() {
            return Ok(());
        }
        return Err("The selected model does not accept a reasoning effort level".into());
    }
    if !selected.efforts.iter().any(|e| e == effort) {
        return Err("That reasoning effort is not supported by the selected model".into());
    }
    Ok(())
}

fn default_codex_home() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|p| p.join(".codex")))
}

fn default_antigravity_cli_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".gemini")
        .join("antigravity-cli")
}

fn default_antigravity_roles_path() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("AgentControlCenter")
        .join("antigravity-roles.json")
}

fn role_label(key: &str) -> &'static str {
    match key {
        "planner" => "Planner",
        "coder" => "Coder",
        "mobile-dev" => "Mobile Dev",
        "tester" => "Tester",
        "reviewer" => "Reviewer",
        _ => "Unknown",
    }
}

fn item_string(item: Option<&Item>) -> String {
    item.and_then(Item::as_str).unwrap_or("").into()
}

fn replace_root_string(doc: &mut DocumentMut, key: &str, replacement: &str) {
    if let Some(existing) = doc[key].as_value_mut() {
        let decor = existing.decor().clone();
        let mut next = TomlValue::from(replacement);
        *next.decor_mut() = decor;
        *existing = next;
    } else {
        doc[key] = value(replacement);
    }
}

fn revision_for(bytes: &[u8]) -> String {
    let mut state = 0xcbf29ce484222325u64;
    for byte in bytes {
        state ^= *byte as u64;
        state = state.wrapping_mul(0x100000001b3);
    }
    format!("{state:016x}")
}

fn combined_revision(a: &[u8], b: &[u8]) -> String {
    let mut state = 0xcbf29ce484222325u64;
    for byte in a {
        state ^= *byte as u64;
        state = state.wrapping_mul(0x100000001b3);
    }
    state ^= 0xffu64;
    state = state.wrapping_mul(0x100000001b3);
    for byte in b {
        state ^= *byte as u64;
        state = state.wrapping_mul(0x100000001b3);
    }
    format!("{state:016x}")
}

fn unique_file(parent: &Path, base: &str) -> Result<PathBuf, String> {
    for number in 0..1000 {
        let p = parent.join(if number == 0 {
            base.into()
        } else {
            format!("{base}.{number}")
        });
        if !p.exists() {
            return Ok(p);
        }
    }
    Err("Could not create a unique backup name".into())
}

#[cfg(unix)]
fn existing_unix_mode(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).ok().map(|m| m.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
fn existing_unix_mode(_path: &Path) -> Option<u32> {
    None
}

fn write_new_with_mode(path: &Path, contents: &[u8], mode: Option<u32>) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode.unwrap_or(0o600));
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut file = options.open(path).map_err(|e| e.to_string())?;
    file.write_all(contents)
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())?;
    #[cfg(unix)]
    if let Some(m) = mode {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(m)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn replace_file_atomically(temp: &Path, target: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        fs::rename(temp, target).map_err(|e| e.to_string())
    }
    #[cfg(not(unix))]
    {
        if target.exists() {
            let _ = fs::remove_file(target);
        }
        fs::rename(temp, target).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (PathBuf, SettingsService) {
        let root = std::env::temp_dir().join(format!(
            "acc-settings-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("agents")).unwrap();
        fs::write(
            root.join("config.toml"),
            "# preserved\nmodel = \"old\" # primary choice\nmodel_reasoning_effort = \"low\" # reasoning choice\nextra = \"keep\"\n",
        )
        .unwrap();
        for role in ["coder", "mobile-dev", "tester", "reviewer"] {
            fs::write(root.join("agents").join(format!("{role}.toml")), format!("# {role}\nname = \"{role}\"\nmodel = \"old\" # primary choice\nmodel_reasoning_effort = \"low\" # reasoning choice\n" )).unwrap();
        }
        fs::write(root.join("models_cache.json"), r#"{"fetched_at":"2026-10-01T00:00:00Z","models":[{"slug":"new","display_name":"New","visibility":"list","supported_reasoning_levels":[{"effort":"high"},{"effort":"low"}],"default_reasoning_level":"low"},{"slug":"hidden","visibility":"hidden","supported_reasoning_levels":[{"effort":"low"}]}]}"#).unwrap();
        let service = SettingsService::with_home(root.clone()).unwrap();
        (root, service)
    }
    #[test]
    fn save_preserves_toml_and_creates_backup() {
        let (root, service) = fixture();
        let r = service
            .get()
            .roles
            .into_iter()
            .find(|r| r.key == "coder")
            .unwrap();
        let saved = service.save("coder", "new", "high", &r.revision).unwrap();
        assert!(saved.changed);
        assert!(Path::new(&saved.backup_path).is_file());
        assert_eq!(
            fs::read_to_string(&saved.backup_path).unwrap(),
            "# coder\nname = \"coder\"\nmodel = \"old\" # primary choice\nmodel_reasoning_effort = \"low\" # reasoning choice\n"
        );
        let now = fs::read_to_string(root.join("agents/coder.toml")).unwrap();
        assert!(now.contains("# coder"));
        assert!(now.contains("model = \"new\""));
        assert!(now.contains("model_reasoning_effort = \"high\""));
        assert!(now.contains("# primary choice"));
        assert!(now.contains("# reasoning choice"));
        assert_eq!(
            fs::read_to_string(root.join("config.toml")).unwrap(),
            "# preserved\nmodel = \"old\" # primary choice\nmodel_reasoning_effort = \"low\" # reasoning choice\nextra = \"keep\"\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("agents/tester.toml")).unwrap(),
            "# tester\nname = \"tester\"\nmodel = \"old\" # primary choice\nmodel_reasoning_effort = \"low\" # reasoning choice\n"
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn rejects_invalid_choice_without_writing() {
        let (root, service) = fixture();
        let r = service
            .get()
            .roles
            .into_iter()
            .find(|r| r.key == "coder")
            .unwrap();
        assert!(service.save("coder", "hidden", "low", &r.revision).is_err());
        assert!(fs::read_to_string(root.join("agents/coder.toml"))
            .unwrap()
            .contains("model = \"old\""));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn rejects_revision_conflict_and_is_noop_when_equal() {
        let (root, service) = fixture();
        let r = service
            .get()
            .roles
            .into_iter()
            .find(|r| r.key == "coder")
            .unwrap();
        assert!(
            !service
                .save("coder", "old", "low", &r.revision)
                .unwrap()
                .changed
        );
        fs::write(
            root.join("agents/coder.toml"),
            "name = \"coder\"\nmodel = \"old\"\nmodel_reasoning_effort = \"low\"\n# changed\n",
        )
        .unwrap();
        assert!(service.save("coder", "new", "high", &r.revision).is_err());
        assert!(fs::read_to_string(root.join("agents/coder.toml"))
            .unwrap()
            .contains("# changed"));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn role_allowlist_and_catalog_are_narrow() {
        let (root, service) = fixture();
        assert!(service.save("../../config", "new", "low", "x").is_err());
        let s = service.get();
        assert_eq!(s.models.len(), 1);
        assert_eq!(s.models[0].id, "new");
        assert_eq!(s.models[0].default_effort, "low");
        assert_eq!(s.roles.len(), 5);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_codex_home_degrades_gracefully_without_error() {
        let root = std::env::temp_dir().join(format!(
            "acc-settings-missing-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let missing_codex = root.join("does-not-exist");
        let agy_dir = root.join("antigravity-cli");
        let roles_path = root.join("antigravity-roles.json");
        let service = SettingsService::with_paths(missing_codex, agy_dir, roles_path);
        let codex = service.get_for_provider(ProviderKind::Codex);
        assert_eq!(codex.provider, "codex");
        assert!(codex.roles.iter().all(|r| !r.editable));
        assert!(codex.roles.iter().all(|r| !r.warning.is_empty()));
        assert!(!codex.warning.is_empty());
    }

    #[test]
    fn malformed_agent_toml_does_not_break_other_roles() {
        let (root, service) = fixture();
        fs::write(root.join("agents/broken.toml"), "name = [unclosed").unwrap();
        let settings = service.get_for_provider(ProviderKind::Codex);
        let coder = settings.roles.iter().find(|r| r.key == "coder").unwrap();
        assert!(coder.editable);
        let saved = service
            .save_for_provider(ProviderKind::Codex, "coder", "new", "high", &coder.revision)
            .unwrap();
        assert!(saved.changed);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn parse_agy_models_output_groups_thinking_levels_and_keeps_effortless_orchestrator() {
        let sample = "\
gemini-4-neon-xhigh  Gemini Neon (XHigh)
gemini-4-neon-high  Gemini Neon (High)
gemini-pro-orchestrator-neon  Orchestrator (Neon)
";
        let options = parse_agy_models_output(sample);
        assert_eq!(options.len(), 2);
        let neon = options.iter().find(|m| m.label == "Gemini Neon").unwrap();
        assert_eq!(neon.id, "gemini-4-neon");
        assert_eq!(neon.efforts, vec!["high", "xhigh"]);
        assert_eq!(neon.default_effort, "high");

        let orch = options
            .iter()
            .find(|m| m.id == "gemini-pro-orchestrator-neon")
            .unwrap();
        assert_eq!(orch.label, "Orchestrator (Neon)");
        assert!(orch.efforts.is_empty());
        assert!(orch.default_effort.is_empty());
    }

    #[test]
    fn antigravity_save_planner_updates_settings_json_and_roles_json_preserving_other_keys_and_optional_effort() {
        let root = std::env::temp_dir().join(format!(
            "acc-settings-agy-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let agy_dir = root.join("antigravity-cli");
        fs::create_dir_all(&agy_dir).unwrap();
        let settings_json = agy_dir.join("settings.json");
        fs::write(
            &settings_json,
            r#"{"agentMode":"auto","model":"Gemini Neon (High)"}"#,
        )
        .unwrap();
        let roles_path = root.join("app-data/antigravity-roles.json");
        let service =
            SettingsService::with_paths(root.join("missing-codex"), agy_dir.clone(), roles_path.clone());

        let initial = service.get_for_provider(ProviderKind::Antigravity);
        assert_eq!(initial.provider, "antigravity");
        let planner = initial.roles.iter().find(|r| r.key == "planner").unwrap();
        assert!(planner.editable);
        assert_eq!(planner.model, "gemini-4-neon");
        assert_eq!(planner.effort, "high");

        let saved_planner = service
            .save_for_provider(
                ProviderKind::Antigravity,
                "planner",
                "gemini-pro-orchestrator-neon",
                "",
                &planner.revision,
            )
            .unwrap();
        assert!(saved_planner.changed);
        assert!(Path::new(&saved_planner.backup_path).is_file());
        let parsed_settings: Value =
            serde_json::from_str(&fs::read_to_string(&settings_json).unwrap()).unwrap();
        assert_eq!(parsed_settings["agentMode"], "auto");
        assert_eq!(parsed_settings["model"], "Orchestrator (Neon)");
        let parsed_roles: Value =
            serde_json::from_str(&fs::read_to_string(&roles_path).unwrap()).unwrap();
        assert_eq!(
            parsed_roles["roles"]["planner"]["model"],
            "gemini-pro-orchestrator-neon"
        );
        assert_eq!(parsed_roles["roles"]["planner"]["effort"], "");

        // Saving coder writes only antigravity-roles.json and leaves settings.json untouched.
        let before_settings_raw = fs::read_to_string(&settings_json).unwrap();
        let coder = saved_planner
            .settings
            .roles
            .iter()
            .find(|r| r.key == "coder")
            .unwrap();
        let saved_coder = service
            .save_for_provider(
                ProviderKind::Antigravity,
                "coder",
                "gemini-4-neon",
                "xhigh",
                &coder.revision,
            )
            .unwrap();
        assert!(saved_coder.changed);
        assert_eq!(
            fs::read_to_string(&settings_json).unwrap(),
            before_settings_raw
        );
        let parsed_roles_after: Value =
            serde_json::from_str(&fs::read_to_string(&roles_path).unwrap()).unwrap();
        assert_eq!(parsed_roles_after["roles"]["coder"]["model"], "gemini-4-neon");
        assert_eq!(parsed_roles_after["roles"]["coder"]["effort"], "xhigh");

        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn unix_save_preserves_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let (root, service) = fixture();
        let config_path = root.join("config.toml");
        fs::set_permissions(&config_path, fs::Permissions::from_mode(0o600)).unwrap();
        let planner = service
            .get_for_provider(ProviderKind::Codex)
            .roles
            .into_iter()
            .find(|r| r.key == "planner")
            .unwrap();
        let saved = service
            .save_for_provider(ProviderKind::Codex, "planner", "new", "high", &planner.revision)
            .unwrap();
        let new_mode = fs::metadata(&config_path).unwrap().permissions().mode() & 0o777;
        let bak_mode = fs::metadata(&saved.backup_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(new_mode, 0o600);
        assert_eq!(bak_mode, 0o600);
        fs::remove_dir_all(root).unwrap();
    }
}
