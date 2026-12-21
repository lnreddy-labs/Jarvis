use crate::db::{Database, EncryptedSecretRow};
use crate::redact;
use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use jarvis_core::JarvisConfig;
use ring::aead::{self, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use tracing::{info, warn};
use zeroize::Zeroize;

pub const KNOWN_SECRET_ENV_NAMES: &[&str] = &[
    "GEMINI_API_KEY",
    "OPENAI_API_KEY",
    "JARVIS_OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GITHUB_TOKEN",
    "GITHUB_PERSONAL_ACCESS_TOKEN",
    "GH_TOKEN",
    "OPENROUTER_API_KEY",
    "AZURE_OPENAI_API_KEY",
    "OLLAMA_API_KEY",
    "GROQ_API_KEY",
    "VOICE_AZURE_OPENAI_API_KEY",
    "VOICE_OPENAI_API_KEY",
    "VOICE_GEMINI_API_KEY",
    "VOICE_CUSTOM_API_KEY",
    "TEAMS_WEBHOOK_URL",
    "JARVIS_API_TOKEN",
    "JARVIS_INBOX_SECRET",
    "BRAVE_API_KEY",
    "SLACK_BOT_TOKEN",
    "JIRA_API_TOKEN",
    "ATLASSIAN_API_TOKEN",
    "WIZ_CLIENT_SECRET",
    "ARMORCODE_API_KEY",
];

const MIGRATED_COMMENT: &str = "# Migrated to Jarvis encrypted vault";

/// Wrapper around the 32-byte AES-256-GCM master key that zeroizes its memory on drop.
struct MasterKey([u8; 32]);

impl MasterKey {
    fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl Drop for MasterKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum SecretBackendKind {
    WindowsCredentialManager,
    WindowsDpapiFile,
    FileKey,
    EphemeralMemory,
    EnvOnly,
}

impl SecretBackendKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::WindowsCredentialManager => "windows_credential_manager",
            Self::WindowsDpapiFile => "windows_dpapi_file",
            Self::FileKey => "file_key",
            Self::EphemeralMemory => "ephemeral_memory",
            Self::EnvOnly => "env_only",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::WindowsCredentialManager => "Windows Credential Manager + AES-256-GCM",
            Self::WindowsDpapiFile => "Windows DPAPI Key File + AES-256-GCM",
            Self::FileKey => "Local 0600 Key File + AES-256-GCM",
            Self::EphemeralMemory => "In-Memory Ephemeral Key + AES-256-GCM",
            Self::EnvOnly => "Environment Variables Only",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSecret {
    #[allow(dead_code)]
    pub name: String,
    pub value: String,
    pub source: &'static str, // "env" | "vault" | "dotenv"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretSummary {
    pub name: String,
    pub scope: String,
    pub description: String,
    pub source: String, // "env" | "vault" | "dotenv" | "missing"
    pub configured: bool,
    pub stored_in_vault: bool,
    pub masked_hint: Option<String>,
    pub referenced_by: Vec<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretsStatusResponse {
    pub backend: String,
    pub backend_label: String,
    pub backend_healthy: bool,
    pub backend_detail: String,
    pub scrub_subprocess_env: bool,
    pub dotenv_migratable_count: usize,
    pub dotenv_migratable_keys: Vec<String>,
    pub secrets: Vec<SecretSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportDotenvResult {
    pub imported: Vec<String>,
    pub skipped: Vec<String>,
    pub scrubbed_dotenv: bool,
    pub dotenv_path: String,
}

#[derive(Debug, Clone)]
pub struct KnownSecretSlot {
    pub name: String,
    pub scope: String,
    pub description: String,
    pub referenced_by: Vec<String>,
}

pub struct SecretStore {
    db: Arc<Database>,
    master_key: Option<MasterKey>,
    backend: SecretBackendKind,
    backend_healthy: bool,
    backend_detail: String,
    scrub_subprocess_env: bool,
    dotenv_path: PathBuf,
    dotenv_fallback: RwLock<HashMap<String, String>>,
    known_secret_keys: RwLock<HashSet<String>>,
}

impl SecretStore {
    /// Initializes the production Hybrid Envelope `SecretStore`:
    /// - Master key in Windows Credential Manager (`<service_name>:master-key`) or DPAPI fallback file (`./data/.jarvis_master.dpapi`),
    ///   or `0600` key file on non-Windows, or degraded `env_only` mode if requested / all key backends fail.
    /// - Individual secret values encrypted at rest with AES-256-GCM in SQLite `secrets` table.
    pub fn open(
        db: Arc<Database>,
        cfg: &JarvisConfig,
        dotenv_path: PathBuf,
        dotenv_fallback: HashMap<String, String>,
    ) -> Self {
        let data_dir = Path::new(&cfg.daemon.db_path)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("./data"))
            .to_path_buf();

        let service_name = {
            let trimmed = cfg.secrets.service_name.trim();
            if trimmed.is_empty() {
                "jarvisd".to_string()
            } else {
                trimmed.to_string()
            }
        };
        let requested_backend = cfg.secrets.backend.trim().to_ascii_lowercase();

        let (master_key, backend, backend_healthy, backend_detail) =
            init_master_key(&requested_backend, &service_name, &data_dir);

        let mut known: HashSet<String> = KNOWN_SECRET_ENV_NAMES
            .iter()
            .map(|s| s.to_string())
            .collect();
        for name in collect_configured_secret_names(cfg) {
            known.insert(name);
        }
        for k in dotenv_fallback.keys() {
            known.insert(k.clone());
        }

        info!(
            backend = backend.as_str(),
            healthy = backend_healthy,
            scrub_subprocess_env = cfg.secrets.scrub_subprocess_env,
            dotenv_isolated_keys = dotenv_fallback.len(),
            detail = %backend_detail,
            "Initialized Jarvis SecretStore"
        );

        let store = Self {
            db,
            master_key,
            backend,
            backend_healthy,
            backend_detail,
            scrub_subprocess_env: cfg.secrets.scrub_subprocess_env,
            dotenv_path,
            dotenv_fallback: RwLock::new(dotenv_fallback),
            known_secret_keys: RwLock::new(known),
        };
        store.sync_redactor();
        store
    }

    /// Deterministic in-memory ephemeral key store for unit tests (never touches OS Credential Manager or disk key files).
    pub fn new_in_memory(db: Arc<Database>, scrub_subprocess_env: bool) -> Self {
        let key = generate_random_key().expect("SystemRandom failed generating test master key");
        Self::new_with_key(
            db,
            key,
            scrub_subprocess_env,
            PathBuf::from(".env"),
            HashMap::new(),
        )
    }

    /// Deterministic store using a caller-supplied 32-byte key (useful for persistence / tamper / migration tests).
    pub fn new_with_key(
        db: Arc<Database>,
        key: [u8; 32],
        scrub_subprocess_env: bool,
        dotenv_path: PathBuf,
        dotenv_fallback: HashMap<String, String>,
    ) -> Self {
        let mut known: HashSet<String> = KNOWN_SECRET_ENV_NAMES
            .iter()
            .map(|s| s.to_string())
            .collect();
        for k in dotenv_fallback.keys() {
            known.insert(k.clone());
        }

        let store = Self {
            db,
            master_key: Some(MasterKey(key)),
            backend: SecretBackendKind::EphemeralMemory,
            backend_healthy: true,
            backend_detail: "Using ephemeral in-memory AES-256-GCM master key (test mode)"
                .to_string(),
            scrub_subprocess_env,
            dotenv_path,
            dotenv_fallback: RwLock::new(dotenv_fallback),
            known_secret_keys: RwLock::new(known),
        };
        store.sync_redactor();
        store
    }

    #[allow(dead_code)]
    pub fn new_env_only(
        db: Arc<Database>,
        scrub_subprocess_env: bool,
        dotenv_path: PathBuf,
        dotenv_fallback: HashMap<String, String>,
    ) -> Self {
        let mut known: HashSet<String> = KNOWN_SECRET_ENV_NAMES
            .iter()
            .map(|s| s.to_string())
            .collect();
        for k in dotenv_fallback.keys() {
            known.insert(k.clone());
        }

        let store = Self {
            db,
            master_key: None,
            backend: SecretBackendKind::EnvOnly,
            backend_healthy: true,
            backend_detail: "Vault disabled (env_only mode)".to_string(),
            scrub_subprocess_env,
            dotenv_path,
            dotenv_fallback: RwLock::new(dotenv_fallback),
            known_secret_keys: RwLock::new(known),
        };
        store.sync_redactor();
        store
    }

    pub fn backend_kind(&self) -> SecretBackendKind {
        self.backend
    }

    #[allow(dead_code)]
    pub fn backend_healthy(&self) -> bool {
        self.backend_healthy
    }

    pub fn backend_detail(&self) -> &str {
        &self.backend_detail
    }

    pub fn is_vault_writable(&self) -> bool {
        self.master_key.is_some()
    }

    pub fn scrub_subprocess_env(&self) -> bool {
        self.scrub_subprocess_env
    }

    #[allow(dead_code)]
    pub fn dotenv_path(&self) -> &Path {
        &self.dotenv_path
    }

    /// Resolution precedence:
    /// 1. Real process environment variable (`std::env::var(name)`, non-empty) -> `"env"`
    /// 2. Encrypted SQLite vault -> `"vault"`
    /// 3. Isolated `.env` fallback map -> `"dotenv"`
    pub fn resolve(&self, name: &str) -> Option<ResolvedSecret> {
        let key = name.trim();
        if key.is_empty() {
            return None;
        }

        if let Ok(env_val) = std::env::var(key) {
            let trimmed = env_val.trim();
            if !trimmed.is_empty() {
                return Some(ResolvedSecret {
                    name: key.to_string(),
                    value: trimmed.to_string(),
                    source: "env",
                });
            }
        }

        if let Some(vault_val) = self.get_vault_plaintext(key) {
            let trimmed = vault_val.trim();
            if !trimmed.is_empty() {
                return Some(ResolvedSecret {
                    name: key.to_string(),
                    value: trimmed.to_string(),
                    source: "vault",
                });
            }
        }

        if let Ok(guard) = self.dotenv_fallback.read() {
            if let Some(dot_val) = guard.get(key) {
                let trimmed = dot_val.trim();
                if !trimmed.is_empty() {
                    return Some(ResolvedSecret {
                        name: key.to_string(),
                        value: trimmed.to_string(),
                        source: "dotenv",
                    });
                }
            }
        }

        None
    }

    pub fn get(&self, name: &str) -> Option<String> {
        self.resolve(name).map(|r| r.value)
    }

    pub fn get_non_placeholder(&self, name: &str) -> Option<String> {
        self.resolve(name)
            .map(|r| r.value)
            .filter(|v| !is_placeholder_secret(v))
    }

    pub fn is_configured(&self, name: &str) -> bool {
        self.get_non_placeholder(name).is_some()
    }

    /// Registers a secret env var name at runtime so subprocess scrubbing and log redaction cover it immediately.
    pub fn register_secret_key_name(&self, raw_name: &str) {
        let trimmed = raw_name.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.known_secret_keys.write() {
            guard.insert(trimmed.to_string());
        }
        self.sync_redactor();
    }

    /// Returns true if `key` is stored in the vault, present in isolated `.env`, or a known/configured secret key.
    pub fn is_managed_secret_key(&self, key: &str) -> bool {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return false;
        }
        if let Ok(guard) = self.known_secret_keys.read() {
            if guard.iter().any(|k| k.eq_ignore_ascii_case(trimmed)) {
                return true;
            }
        }
        if let Ok(guard) = self.dotenv_fallback.read() {
            if guard.keys().any(|k| k.eq_ignore_ascii_case(trimmed)) {
                return true;
            }
        }
        if let Ok(Some(_)) = self.db.get_secret_row(trimmed) {
            return true;
        }
        false
    }

    pub fn get_vault_plaintext(&self, name: &str) -> Option<String> {
        let master = self.master_key.as_ref()?;
        let row = match self.db.get_secret_row(name) {
            Ok(Some(r)) => r,
            Ok(None) => return None,
            Err(err) => {
                warn!(secret = %name, error = %err, "Failed reading secret row from SQLite");
                return None;
            }
        };
        match decrypt_secret(master.as_bytes(), &row.name, &row.nonce, &row.ciphertext) {
            Ok(plaintext) => Some(plaintext),
            Err(err) => {
                warn!(
                    secret = %name,
                    error = %err,
                    "Failed to decrypt secret from SQLite vault (key mismatch or tampered row)"
                );
                None
            }
        }
    }

    pub fn set_secret(
        &self,
        raw_name: &str,
        raw_value: &str,
        scope: &str,
        description: &str,
    ) -> Result<EncryptedSecretRow> {
        let name = validate_secret_name(raw_name)?;
        let value = raw_value.trim();
        if value.is_empty() {
            return Err(anyhow!("secret value must not be empty"));
        }
        let master = self.master_key.as_ref().ok_or_else(|| {
            anyhow!(
                "encrypted vault is unavailable ({}): {}",
                self.backend.as_str(),
                self.backend_detail
            )
        })?;

        let norm_scope = normalize_scope(scope);
        let desc = description.trim();
        let (nonce, ciphertext) = encrypt_secret(master.as_bytes(), &name, value)?;
        let masked_hint = generate_masked_hint(value);

        let row = self.db.upsert_secret_row(
            &name,
            &norm_scope,
            desc,
            &nonce,
            &ciphertext,
            &masked_hint,
        )?;

        if let Ok(mut guard) = self.known_secret_keys.write() {
            guard.insert(name);
        }
        self.sync_redactor();
        Ok(row)
    }

    pub fn delete_secret(&self, raw_name: &str) -> Result<bool> {
        let name = validate_secret_name(raw_name)?;
        let deleted = self.db.delete_secret_row(&name)?;
        self.sync_redactor();
        Ok(deleted)
    }

    /// Imports all sensitive keys present in `.env` (not already in vault, or updates them if empty)
    /// into the encrypted SQLite vault. When `scrub_dotenv` is true, safely rewrites `.env` replacing
    /// migrated secret values with empty (`KEY=`) preceded by `# Migrated to Jarvis encrypted vault`,
    /// preserving all non-secret lines and comments.
    pub fn import_dotenv(
        &self,
        scrub_dotenv: bool,
        extra_secret_keys: &[String],
    ) -> Result<ImportDotenvResult> {
        if self.master_key.is_none() {
            return Err(anyhow!(
                "encrypted vault is unavailable ({}): {}",
                self.backend.as_str(),
                self.backend_detail
            ));
        }

        let path_str = self.dotenv_path.to_string_lossy().to_string();
        if !self.dotenv_path.exists() {
            return Ok(ImportDotenvResult {
                imported: Vec::new(),
                skipped: Vec::new(),
                scrubbed_dotenv: false,
                dotenv_path: path_str,
            });
        }

        let contents = fs::read_to_string(&self.dotenv_path).with_context(|| {
            format!("failed to read .env file at {}", self.dotenv_path.display())
        })?;
        let parsed = parse_dotenv_map(&contents);

        let mut sensitive_keys: Vec<String> = parsed
            .keys()
            .filter(|k| is_sensitive_dotenv_key(k, extra_secret_keys))
            .cloned()
            .collect();
        sensitive_keys.sort();

        let mut imported = Vec::new();
        let mut skipped = Vec::new();

        for key in sensitive_keys {
            let Some(val) = parsed.get(&key) else {
                continue;
            };
            let trimmed = val.trim();
            if trimmed.is_empty() || is_placeholder_secret(trimmed) {
                continue;
            }
            if validate_secret_name(&key).is_err() {
                skipped.push(key);
                continue;
            }

            let existing_non_empty = self
                .get_vault_plaintext(&key)
                .map(|v| !v.trim().is_empty())
                .unwrap_or(false);
            if existing_non_empty {
                skipped.push(key);
                continue;
            }

            let scope = infer_scope_for_key(&key);
            let desc = default_description_for_key(&key);
            self.set_secret(&key, trimmed, scope, desc)?;
            imported.push(key);
        }

        let mut scrubbed = false;
        if scrub_dotenv && !imported.is_empty() {
            let migrated_set: HashSet<String> = imported.iter().cloned().collect();
            let rewritten = scrub_dotenv_contents(&contents, &migrated_set);
            let tmp_path = self.dotenv_path.with_extension("env.tmp");
            if fs::write(&tmp_path, &rewritten).is_ok() {
                if fs::rename(&tmp_path, &self.dotenv_path).is_err() {
                    fs::write(&self.dotenv_path, &rewritten)?;
                    let _ = fs::remove_file(&tmp_path);
                }
            } else {
                fs::write(&self.dotenv_path, &rewritten)?;
            }
            scrubbed = true;
        }

        // Refresh isolated dotenv_fallback map from current .env contents on disk
        let refreshed_contents = fs::read_to_string(&self.dotenv_path).unwrap_or_default();
        let refreshed_parsed = parse_dotenv_map(&refreshed_contents);
        let mut new_fallback = HashMap::new();
        for (k, v) in refreshed_parsed {
            if is_sensitive_dotenv_key(&k, extra_secret_keys) && !v.trim().is_empty() {
                new_fallback.insert(k, v);
            }
        }
        if let Ok(mut guard) = self.dotenv_fallback.write() {
            *guard = new_fallback;
        }

        self.sync_redactor();

        Ok(ImportDotenvResult {
            imported,
            skipped,
            scrubbed_dotenv: scrubbed,
            dotenv_path: path_str,
        })
    }

    /// Synchronizes all active secret plaintexts into the global runtime redactor (`redact.rs`).
    pub fn sync_redactor(&self) {
        let mut values: Vec<String> = Vec::new();

        if let Some(ref master) = self.master_key {
            if let Ok(rows) = self.db.list_secret_rows() {
                for row in rows {
                    if let Ok(pt) =
                        decrypt_secret(master.as_bytes(), &row.name, &row.nonce, &row.ciphertext)
                    {
                        if !pt.trim().is_empty() && !is_placeholder_secret(&pt) {
                            values.push(pt);
                        }
                    }
                }
            }
        }

        if let Ok(guard) = self.dotenv_fallback.read() {
            for val in guard.values() {
                if !val.trim().is_empty() && !is_placeholder_secret(val) {
                    values.push(val.clone());
                }
            }
        }

        if let Ok(guard) = self.known_secret_keys.read() {
            for key in guard.iter() {
                if let Ok(env_val) = std::env::var(key) {
                    if !env_val.trim().is_empty() && !is_placeholder_secret(&env_val) {
                        values.push(env_val);
                    }
                }
            }
        }

        redact::set_runtime_secrets(values);
    }

    pub fn dotenv_migratable_keys(&self) -> Vec<String> {
        let vault_names: HashSet<String> = self
            .db
            .list_secret_rows()
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.name)
            .collect();
        let mut keys: Vec<String> = self
            .dotenv_fallback
            .read()
            .map(|guard| {
                guard
                    .iter()
                    .filter(|(k, v)| {
                        !v.trim().is_empty()
                            && !is_placeholder_secret(v)
                            && !vault_names.contains(k.as_str())
                    })
                    .map(|(k, _)| k.clone())
                    .collect()
            })
            .unwrap_or_default();
        keys.sort();
        keys
    }

    /// Builds the full `GET /api/secrets` payload merging stored vault rows, known referenced slots,
    /// and isolated `.env` sensitive keys. NEVER exposes plaintext values.
    pub fn status_response(&self, slots: Vec<KnownSecretSlot>) -> SecretsStatusResponse {
        let vault_rows: HashMap<String, EncryptedSecretRow> = self
            .db
            .list_secret_rows()
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r.name.clone(), r))
            .collect();

        // Merge known slots by name
        let mut merged_slots: BTreeMap<String, KnownSecretSlot> = BTreeMap::new();
        for slot in slots {
            let name = slot.name.trim().to_string();
            if name.is_empty() {
                continue;
            }
            let entry = merged_slots.entry(name.clone()).or_insert_with(|| KnownSecretSlot {
                name,
                scope: slot.scope.clone(),
                description: slot.description.clone(),
                referenced_by: Vec::new(),
            });
            if entry.description.is_empty() && !slot.description.is_empty() {
                entry.description = slot.description.clone();
            }
            for r in slot.referenced_by {
                if !entry.referenced_by.contains(&r) {
                    entry.referenced_by.push(r);
                }
            }
        }

        // Collect union of all secret names
        let mut all_names: HashSet<String> = HashSet::new();
        for k in merged_slots.keys() {
            all_names.insert(k.clone());
        }
        for k in vault_rows.keys() {
            all_names.insert(k.clone());
        }
        if let Ok(guard) = self.dotenv_fallback.read() {
            for (k, v) in guard.iter() {
                if !v.trim().is_empty() && !is_placeholder_secret(v) {
                    all_names.insert(k.clone());
                }
            }
        }

        let mut secrets: Vec<SecretSummary> = all_names
            .into_iter()
            .map(|name| {
                let slot = merged_slots.get(&name);
                let row = vault_rows.get(&name);
                self.build_summary(&name, slot, row)
            })
            .collect();

        secrets.sort_by(|a, b| {
            scope_sort_rank(&a.scope)
                .cmp(&scope_sort_rank(&b.scope))
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        });

        let migratable_keys = self.dotenv_migratable_keys();

        SecretsStatusResponse {
            backend: self.backend.as_str().to_string(),
            backend_label: self.backend.label().to_string(),
            backend_healthy: self.backend_healthy,
            backend_detail: self.backend_detail.clone(),
            scrub_subprocess_env: self.scrub_subprocess_env,
            dotenv_migratable_count: migratable_keys.len(),
            dotenv_migratable_keys: migratable_keys,
            secrets,
        }
    }

    pub fn summary_for_name(&self, name: &str, slots: &[KnownSecretSlot]) -> SecretSummary {
        let mut combined_slot: Option<KnownSecretSlot> = None;
        for s in slots {
            if s.name == name {
                let entry = combined_slot.get_or_insert_with(|| KnownSecretSlot {
                    name: s.name.clone(),
                    scope: s.scope.clone(),
                    description: s.description.clone(),
                    referenced_by: Vec::new(),
                });
                if entry.description.is_empty() && !s.description.is_empty() {
                    entry.description = s.description.clone();
                }
                for r in &s.referenced_by {
                    if !entry.referenced_by.contains(r) {
                        entry.referenced_by.push(r.clone());
                    }
                }
            }
        }
        let row = self.db.get_secret_row(name).ok().flatten();
        self.build_summary(name, combined_slot.as_ref(), row.as_ref())
    }

    fn build_summary(
        &self,
        name: &str,
        slot: Option<&KnownSecretSlot>,
        row: Option<&EncryptedSecretRow>,
    ) -> SecretSummary {
        let resolved = self.resolve(name);
        let stored_in_vault = row.is_some();

        let (source, configured, masked_hint) = match resolved {
            Some(ref res) if !is_placeholder_secret(&res.value) => {
                let hint = if res.source == "vault" {
                    row.map(|r| r.masked_hint.clone())
                        .unwrap_or_else(|| generate_masked_hint(&res.value))
                } else {
                    generate_masked_hint(&res.value)
                };
                (res.source.to_string(), true, Some(hint))
            }
            _ => ("missing".to_string(), false, None),
        };

        let scope = row
            .map(|r| r.scope.clone())
            .filter(|s| !s.trim().is_empty() && s != "custom")
            .or_else(|| slot.map(|s| s.scope.clone()))
            .or_else(|| row.map(|r| r.scope.clone()))
            .unwrap_or_else(|| infer_scope_for_key(name).to_string());

        let description = row
            .map(|r| r.description.clone())
            .filter(|d| !d.trim().is_empty())
            .or_else(|| slot.map(|s| s.description.clone()).filter(|d| !d.is_empty()))
            .unwrap_or_else(|| default_description_for_key(name).to_string());

        let mut referenced_by = slot
            .map(|s| s.referenced_by.clone())
            .unwrap_or_default();
        referenced_by.sort();
        referenced_by.dedup();

        SecretSummary {
            name: name.to_string(),
            scope,
            description,
            source,
            configured,
            stored_in_vault,
            masked_hint,
            referenced_by,
            updated_at: row.map(|r| r.updated_at.clone()),
        }
    }
}

fn scope_sort_rank(scope: &str) -> u8 {
    match scope {
        "provider" => 0,
        "voice" => 1,
        "mcp" => 2,
        "notification" => 3,
        "security" => 4,
        _ => 5,
    }
}

pub fn validate_secret_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("secret name is required"));
    }
    if trimmed.len() > 128 {
        return Err(anyhow!("secret name must be 128 characters or fewer"));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    {
        return Err(anyhow!(
            "secret name `{trimmed}` may only contain ASCII letters, digits, '_', '.', and '-'"
        ));
    }
    Ok(trimmed.to_string())
}

pub fn normalize_scope(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "provider" | "providers" => "provider".to_string(),
        "voice" | "stt" => "voice".to_string(),
        "mcp" => "mcp".to_string(),
        "notification" | "notifications" => "notification".to_string(),
        "security" => "security".to_string(),
        _ => "custom".to_string(),
    }
}

pub fn infer_scope_for_key(key: &str) -> &'static str {
    let upper = key.to_ascii_uppercase();
    if upper.starts_with("VOICE_") {
        "voice"
    } else if upper.contains("WEBHOOK") || upper.contains("TEAMS") || upper.contains("SLACK") {
        "notification"
    } else if upper == "JARVIS_API_TOKEN" || upper == "JARVIS_INBOX_SECRET" {
        "security"
    } else if upper.contains("GEMINI")
        || upper.contains("OPENAI")
        || upper.contains("ANTHROPIC")
        || upper.contains("OPENROUTER")
        || upper.contains("AZURE_OPENAI")
        || upper.contains("GROQ")
        || upper.contains("OLLAMA")
        || upper == "GITHUB_TOKEN"
    {
        "provider"
    } else if upper.contains("MCP")
        || upper.contains("GITHUB")
        || upper.contains("JIRA")
        || upper.contains("ATLASSIAN")
        || upper.contains("BRAVE")
    {
        "mcp"
    } else {
        "custom"
    }
}

pub fn default_description_for_key(key: &str) -> &'static str {
    match key.to_ascii_uppercase().as_str() {
        "GEMINI_API_KEY" => "Google Gemini API key",
        "JARVIS_OPENAI_API_KEY" | "OPENAI_API_KEY" => "OpenAI-compatible provider API key",
        "ANTHROPIC_API_KEY" => "Anthropic Claude API key",
        "OPENROUTER_API_KEY" => "OpenRouter API key",
        "AZURE_OPENAI_API_KEY" => "Azure OpenAI API key",
        "VOICE_AZURE_OPENAI_API_KEY" => "Dedicated Azure OpenAI Voice STT API key",
        "VOICE_OPENAI_API_KEY" => "Dedicated OpenAI Voice STT API key",
        "VOICE_GEMINI_API_KEY" => "Dedicated Google Gemini Voice STT API key",
        "VOICE_CUSTOM_API_KEY" => "Dedicated custom OpenAI-compatible Voice STT API key",
        "GITHUB_TOKEN" => "GitHub Copilot / GitHub personal access token",
        "GITHUB_PERSONAL_ACCESS_TOKEN" => "GitHub MCP server personal access token",
        "TEAMS_WEBHOOK_URL" => "Microsoft Teams incoming webhook URL",
        "JARVIS_API_TOKEN" => "Bearer token protecting /api/* and /ws",
        "JARVIS_INBOX_SECRET" => "Shared secret validating POST /api/inbox/:source",
        _ => "",
    }
}

/// Char-safe masked preview: if >= 10 chars, shows first 4 + `••••` + last 4; otherwise `••••••••`.
pub fn generate_masked_hint(val: &str) -> String {
    let trimmed = val.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() >= 10 {
        let prefix: String = chars[..4].iter().collect();
        let suffix: String = chars[chars.len() - 4..].iter().collect();
        format!("{prefix}••••{suffix}")
    } else {
        "••••••••".to_string()
    }
}

pub fn is_placeholder_secret(val: &str) -> bool {
    let lower = val.trim().to_ascii_lowercase();
    lower.is_empty()
        || lower == "ghp_your_token_here"
        || lower == "sk-your-key-here"
        || lower.contains("your_token_here")
        || lower.contains("your-key-here")
        || lower.contains("your-webhook-url")
        || lower.contains("replace_me")
}

/// Collects all secret/credential env var names explicitly configured in `jarvis.toml`.
pub fn collect_configured_secret_names(cfg: &JarvisConfig) -> Vec<String> {
    let mut names = Vec::new();
    let mut push = |s: &str| {
        let trimmed = s.trim();
        if !trimmed.is_empty() && !names.iter().any(|n| n == trimmed) {
            names.push(trimmed.to_string());
        }
    };

    push(&cfg.providers.gemini.api_key_env);
    push(&cfg.providers.openai_compat.api_key_env);
    if let Some(ref byok) = cfg.providers.copilot.byok {
        push(&byok.api_key_env);
        if let Some(ref bearer) = byok.bearer_token_env {
            push(bearer);
        }
    }
    for custom in cfg.providers.custom.values() {
        push(&custom.api_key_env);
    }
    push(&cfg.notifications.teams_webhook_url_env);
    push(&cfg.security.api_token_env);
    push(&cfg.security.inbox_secret_env);
    push(&cfg.voice.azure_api_key_env);
    push(&cfg.voice.openai_api_key_env);
    push(&cfg.voice.gemini_api_key_env);
    push(&cfg.voice.custom_api_key_env);
    push("GITHUB_TOKEN");

    names
}

/// Returns true if a `.env` key should be kept isolated in `SecretStore` and NEVER injected into
/// the daemon process environment via `std::env::set_var`.
pub fn is_sensitive_dotenv_key(key: &str, extra_secret_keys: &[String]) -> bool {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return false;
    }
    let normalized = trimmed.replace('-', "_");
    if redact::is_sensitive_key(&normalized) {
        return true;
    }
    if extra_secret_keys
        .iter()
        .any(|k| k.eq_ignore_ascii_case(trimmed))
    {
        return true;
    }
    KNOWN_SECRET_ENV_NAMES
        .iter()
        .any(|k| k.eq_ignore_ascii_case(trimmed))
}

/// Parses `.env` contents into a key -> value map (ignoring blank lines and `#` comments).
pub fn parse_dotenv_map(contents: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cleaned = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
        if let Some((key, val)) = cleaned.split_once('=') {
            let k = key.trim();
            let v = unquote_dotenv_value(val.trim());
            if !k.is_empty() {
                map.insert(k.to_string(), v);
            }
        }
    }
    map
}

fn unquote_dotenv_value(raw: &str) -> String {
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        raw[1..raw.len() - 1].to_string()
    } else {
        raw.to_string()
    }
}

/// Loads a `.env` file with strict secret isolation:
/// - Non-sensitive config flags/URLs (e.g. `JARVIS_COPILOT_MOCK`, `TIMESHEET_URL`, `GITHUB_REVIEW_REPO`,
///   `JARVIS_CDP_PORT`, `JARVIS_UI_BASE_URL`) are loaded via `std::env::set_var` if not already set.
/// - Sensitive secret keys are NEVER passed to `std::env::set_var`; instead they are returned in the
///   isolated fallback map for `SecretStore`.
pub fn load_non_sensitive_dotenv(
    path: &Path,
    extra_secret_keys: &[String],
) -> HashMap<String, String> {
    let mut isolated_secrets = HashMap::new();
    let Ok(contents) = fs::read_to_string(path) else {
        return isolated_secrets;
    };

    for (k, v) in parse_dotenv_map(&contents) {
        if is_sensitive_dotenv_key(&k, extra_secret_keys) {
            if !v.trim().is_empty() {
                isolated_secrets.insert(k, v);
            }
        } else if std::env::var(&k).is_err() {
            std::env::set_var(&k, &v);
        }
    }

    isolated_secrets
}

/// Rewrites `.env` text replacing migrated secret values with empty (`KEY=`) preceded by
/// `# Migrated to Jarvis encrypted vault`, while preserving all non-secret lines and comments.
pub fn scrub_dotenv_contents(contents: &str, migrated_keys: &HashSet<String>) -> String {
    let line_ending = if contents.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let trailing_newline = contents.ends_with('\n');
    let mut out_lines: Vec<String> = Vec::new();

    for line in contents.lines() {
        let trimmed = line.trim();
        let cleaned = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
        let mut replaced = false;

        if !trimmed.is_empty() && !trimmed.starts_with('#') {
            if let Some((raw_key, _)) = cleaned.split_once('=') {
                let k = raw_key.trim();
                if migrated_keys.contains(k) {
                    let already_commented = out_lines
                        .last()
                        .map(|prev| prev.trim() == MIGRATED_COMMENT)
                        .unwrap_or(false);
                    if !already_commented {
                        out_lines.push(MIGRATED_COMMENT.to_string());
                    }
                    let prefix = if trimmed.starts_with("export ") {
                        "export "
                    } else {
                        ""
                    };
                    out_lines.push(format!("{prefix}{k}="));
                    replaced = true;
                }
            }
        }

        if !replaced {
            out_lines.push(line.to_string());
        }
    }

    let mut result = out_lines.join(line_ending);
    if trailing_newline && !result.ends_with(line_ending) {
        result.push_str(line_ending);
    }
    result
}

// ---------------------------------------------------------------------------
// AES-256-GCM Envelope Encryption Primitives
// ---------------------------------------------------------------------------

fn generate_random_key() -> Result<[u8; 32]> {
    let rng = SystemRandom::new();
    let mut key = [0u8; 32];
    rng.fill(&mut key)
        .map_err(|_| anyhow!("SystemRandom failed to generate 32-byte master key"))?;
    Ok(key)
}

pub fn encrypt_secret(key: &[u8; 32], name: &str, plaintext: &str) -> Result<(Vec<u8>, Vec<u8>)> {
    let rng = SystemRandom::new();
    let mut nonce_bytes = [0u8; aead::NONCE_LEN];
    rng.fill(&mut nonce_bytes)
        .map_err(|_| anyhow!("SystemRandom failed to generate AES-256-GCM nonce"))?;

    let unbound = UnboundKey::new(&aead::AES_256_GCM, key)
        .map_err(|_| anyhow!("failed to initialize AES-256-GCM key"))?;
    let sealing_key = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let aad = Aad::from(name.as_bytes());

    let mut in_out = plaintext.as_bytes().to_vec();
    sealing_key
        .seal_in_place_append_tag(nonce, aad, &mut in_out)
        .map_err(|_| anyhow!("AES-256-GCM encryption failed"))?;

    Ok((nonce_bytes.to_vec(), in_out))
}

pub fn decrypt_secret(
    key: &[u8; 32],
    name: &str,
    nonce_slice: &[u8],
    ciphertext: &[u8],
) -> Result<String> {
    if nonce_slice.len() != aead::NONCE_LEN {
        return Err(anyhow!(
            "invalid AES-256-GCM nonce length: expected {}, got {}",
            aead::NONCE_LEN,
            nonce_slice.len()
        ));
    }
    let mut nonce_bytes = [0u8; aead::NONCE_LEN];
    nonce_bytes.copy_from_slice(nonce_slice);

    let unbound = UnboundKey::new(&aead::AES_256_GCM, key)
        .map_err(|_| anyhow!("failed to initialize AES-256-GCM key"))?;
    let opening_key = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let aad = Aad::from(name.as_bytes());

    let mut in_out = ciphertext.to_vec();
    let result = {
        let decrypted = opening_key
            .open_in_place(nonce, aad, &mut in_out)
            .map_err(|_| anyhow!("AES-256-GCM authentication/decryption failed"))?;
        String::from_utf8(decrypted.to_vec())
            .context("decrypted secret is not valid UTF-8")
    };
    in_out.zeroize();
    result
}

// ---------------------------------------------------------------------------
// Platform Master Key Backends
// ---------------------------------------------------------------------------

fn init_master_key(
    requested_backend: &str,
    service_name: &str,
    data_dir: &Path,
) -> (Option<MasterKey>, SecretBackendKind, bool, String) {
    if requested_backend == "env_only" {
        return (
            None,
            SecretBackendKind::EnvOnly,
            true,
            "Encrypted vault disabled by config (secrets.backend = \"env_only\")".to_string(),
        );
    }

    #[cfg(windows)]
    {
        let target = format!("{service_name}:master-key");
        let dpapi_path = data_dir.join(".jarvis_master.dpapi");

        match requested_backend {
            "dpapi" => match load_or_create_dpapi_key(&dpapi_path) {
                Ok(key) => (
                    Some(MasterKey(key)),
                    SecretBackendKind::WindowsDpapiFile,
                    true,
                    format!(
                        "Master key protected by Windows DPAPI (CurrentUser) at {}",
                        dpapi_path.display()
                    ),
                ),
                Err(err) => (
                    None,
                    SecretBackendKind::EnvOnly,
                    false,
                    format!("Windows DPAPI master key backend failed: {err}"),
                ),
            },
            "keyring" => match load_or_create_windows_credential_key(&target) {
                Ok(key) => (
                    Some(MasterKey(key)),
                    SecretBackendKind::WindowsCredentialManager,
                    true,
                    format!(
                        "Master key stored in Windows Credential Manager (target `{target}`)"
                    ),
                ),
                Err(err) => (
                    None,
                    SecretBackendKind::EnvOnly,
                    false,
                    format!("Windows Credential Manager unavailable: {err}"),
                ),
            },
            _ => {
                // "auto": prefer Windows Credential Manager; if a DPAPI key file already exists
                // and no Credential Manager entry exists, reuse the DPAPI key so existing rows stay decryptable.
                match read_windows_credential_key(&target) {
                    Ok(Some(key)) => {
                        return (
                            Some(MasterKey(key)),
                            SecretBackendKind::WindowsCredentialManager,
                            true,
                            format!(
                                "Master key loaded from Windows Credential Manager (target `{target}`)"
                            ),
                        );
                    }
                    Ok(None) => {
                        if dpapi_path.exists() {
                            if let Ok(key) = load_or_create_dpapi_key(&dpapi_path) {
                                return (
                                    Some(MasterKey(key)),
                                    SecretBackendKind::WindowsDpapiFile,
                                    true,
                                    format!(
                                        "Master key loaded from Windows DPAPI file ({})",
                                        dpapi_path.display()
                                    ),
                                );
                            }
                        }
                        match generate_random_key().and_then(|key| {
                            write_windows_credential_key(&target, &key)?;
                            Ok(key)
                        }) {
                            Ok(key) => {
                                return (
                                    Some(MasterKey(key)),
                                    SecretBackendKind::WindowsCredentialManager,
                                    true,
                                    format!(
                                        "Master key provisioned in Windows Credential Manager (target `{target}`)"
                                    ),
                                );
                            }
                            Err(cred_err) => {
                                warn!(
                                    error = %cred_err,
                                    "Windows Credential Manager write failed; falling back to DPAPI key file"
                                );
                                match load_or_create_dpapi_key(&dpapi_path) {
                                    Ok(key) => {
                                        return (
                                            Some(MasterKey(key)),
                                            SecretBackendKind::WindowsDpapiFile,
                                            true,
                                            format!(
                                                "Fallback to Windows DPAPI key file ({}) — Credential Manager error: {cred_err}",
                                                dpapi_path.display()
                                            ),
                                        );
                                    }
                                    Err(dpapi_err) => {
                                        return (
                                            None,
                                            SecretBackendKind::EnvOnly,
                                            false,
                                            format!(
                                                "Degraded to env_only: Credential Manager ({cred_err}) and DPAPI ({dpapi_err}) both failed"
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                    }
                    Err(cred_err) => {
                        warn!(
                            error = %cred_err,
                            "Windows Credential Manager unavailable; falling back to DPAPI key file"
                        );
                        match load_or_create_dpapi_key(&dpapi_path) {
                            Ok(key) => (
                                Some(MasterKey(key)),
                                SecretBackendKind::WindowsDpapiFile,
                                true,
                                format!(
                                    "Fallback to Windows DPAPI key file ({}) — Credential Manager error: {cred_err}",
                                    dpapi_path.display()
                                ),
                            ),
                            Err(dpapi_err) => (
                                None,
                                SecretBackendKind::EnvOnly,
                                false,
                                format!(
                                    "Degraded to env_only: Credential Manager ({cred_err}) and DPAPI ({dpapi_err}) both failed"
                                ),
                            ),
                        }
                    }
                }
            }
        }
    }

    #[cfg(not(windows))]
    {
        let _ = service_name;
        let key_path = data_dir.join(".jarvis_master.key");
        match load_or_create_unix_key_file(&key_path) {
            Ok(key) => (
                Some(MasterKey(key)),
                SecretBackendKind::FileKey,
                true,
                format!("Master key stored with 0600 permissions at {}", key_path.display()),
            ),
            Err(err) => (
                None,
                SecretBackendKind::EnvOnly,
                false,
                format!("Degraded to env_only: failed loading master key file: {err}"),
            ),
        }
    }
}

#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn read_windows_credential_key(target: &str) -> Result<Option<[u8; 32]>> {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{
        CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC,
    };

    let target_w = to_wide_null(target);
    let mut cred_ptr: *mut CREDENTIALW = std::ptr::null_mut();

    let ok = unsafe { CredReadW(target_w.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        if code == ERROR_NOT_FOUND {
            return Ok(None);
        }
        return Err(anyhow!("CredReadW failed with Win32 error {code}"));
    }

    let result = (|| {
        if cred_ptr.is_null() {
            return Err(anyhow!("CredReadW returned null credential pointer"));
        }
        let cred = unsafe { &*cred_ptr };
        if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
            return Err(anyhow!("Windows Credential Manager entry `{target}` is empty"));
        }
        let blob_slice = unsafe {
            std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
        };
        let mut raw_str = String::from_utf8(blob_slice.to_vec())
            .context("Windows Credential Manager master key is not valid UTF-8")?;
        let mut decoded = BASE64_STANDARD
            .decode(raw_str.trim())
            .context("Windows Credential Manager master key is not valid base64")?;
        raw_str.zeroize();
        if decoded.len() != 32 {
            let len = decoded.len();
            decoded.zeroize();
            return Err(anyhow!(
                "Windows Credential Manager master key has invalid length {len} (expected 32)"
            ));
        }
        let mut key = [0u8; 32];
        key.copy_from_slice(&decoded);
        decoded.zeroize();
        Ok(Some(key))
    })();

    if !cred_ptr.is_null() {
        unsafe { CredFree(cred_ptr as *const _) };
    }

    result
}

#[cfg(windows)]
fn write_windows_credential_key(target: &str, key: &[u8; 32]) -> Result<()> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Security::Credentials::{
        CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    };

    let mut target_w = to_wide_null(target);
    let mut user_w = to_wide_null("jarvisd");
    let mut encoded = BASE64_STANDARD.encode(key);
    let blob_bytes = encoded.as_bytes();

    let cred = CREDENTIALW {
        Flags: 0,
        Type: CRED_TYPE_GENERIC,
        TargetName: target_w.as_mut_ptr(),
        Comment: std::ptr::null_mut(),
        LastWritten: unsafe { std::mem::zeroed() },
        CredentialBlobSize: blob_bytes.len() as u32,
        CredentialBlob: blob_bytes.as_ptr() as *mut u8,
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        AttributeCount: 0,
        Attributes: std::ptr::null_mut(),
        TargetAlias: std::ptr::null_mut(),
        UserName: user_w.as_mut_ptr(),
    };

    let ok = unsafe { CredWriteW(&cred, 0) };
    encoded.zeroize();

    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(anyhow!("CredWriteW failed with Win32 error {code}"));
    }
    Ok(())
}

#[cfg(windows)]
#[allow(dead_code)]
fn delete_windows_credential_key(target: &str) -> Result<bool> {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{CredDeleteW, CRED_TYPE_GENERIC};

    let target_w = to_wide_null(target);
    let ok = unsafe { CredDeleteW(target_w.as_ptr(), CRED_TYPE_GENERIC, 0) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        if code == ERROR_NOT_FOUND {
            return Ok(false);
        }
        return Err(anyhow!("CredDeleteW failed with Win32 error {code}"));
    }
    Ok(true)
}

#[cfg(windows)]
fn load_or_create_windows_credential_key(target: &str) -> Result<[u8; 32]> {
    if let Some(existing) = read_windows_credential_key(target)? {
        return Ok(existing);
    }
    let key = generate_random_key()?;
    write_windows_credential_key(target, &key)?;
    Ok(key)
}

#[cfg(windows)]
fn dpapi_protect(plaintext: &[u8]) -> Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::{GetLastError, LocalFree};
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let desc_w = to_wide_null("Jarvis Encrypted Secrets Vault Master Key");
    let data_in = CRYPT_INTEGER_BLOB {
        cbData: plaintext.len() as u32,
        pbData: plaintext.as_ptr() as *mut u8,
    };
    let mut data_out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };

    let ok = unsafe {
        CryptProtectData(
            &data_in,
            desc_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(anyhow!("CryptProtectData failed with Win32 error {code}"));
    }

    let out = unsafe {
        let slice = std::slice::from_raw_parts(data_out.pbData, data_out.cbData as usize);
        let vec = slice.to_vec();
        LocalFree(data_out.pbData as _);
        vec
    };
    Ok(out)
}

#[cfg(windows)]
fn dpapi_unprotect(ciphertext: &[u8]) -> Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::{GetLastError, LocalFree};
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let data_in = CRYPT_INTEGER_BLOB {
        cbData: ciphertext.len() as u32,
        pbData: ciphertext.as_ptr() as *mut u8,
    };
    let mut data_out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };

    let ok = unsafe {
        CryptUnprotectData(
            &data_in,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(anyhow!("CryptUnprotectData failed with Win32 error {code}"));
    }

    let out = unsafe {
        let slice = std::slice::from_raw_parts_mut(data_out.pbData, data_out.cbData as usize);
        let vec = slice.to_vec();
        slice.zeroize();
        LocalFree(data_out.pbData as _);
        vec
    };
    Ok(out)
}

#[cfg(windows)]
fn load_or_create_dpapi_key(path: &Path) -> Result<[u8; 32]> {
    if path.exists() {
        let encrypted = fs::read(path)
            .with_context(|| format!("failed reading DPAPI master key {}", path.display()))?;
        let mut raw = dpapi_unprotect(&encrypted)?;
        if raw.len() != 32 {
            let len = raw.len();
            raw.zeroize();
            return Err(anyhow!(
                "DPAPI master key has invalid length {len} (expected 32)"
            ));
        }
        let mut key = [0u8; 32];
        key.copy_from_slice(&raw);
        raw.zeroize();
        return Ok(key);
    }

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let key = generate_random_key()?;
    let protected = dpapi_protect(&key)?;
    let tmp = path.with_extension("dpapi.tmp");
    fs::write(&tmp, &protected)?;
    if fs::rename(&tmp, path).is_err() {
        fs::write(path, &protected)?;
        let _ = fs::remove_file(&tmp);
    }
    Ok(key)
}

#[cfg(not(windows))]
fn load_or_create_unix_key_file(path: &Path) -> Result<[u8; 32]> {
    use std::os::unix::fs::PermissionsExt;

    if path.exists() {
        let mut raw_str = fs::read_to_string(path)
            .with_context(|| format!("failed reading master key file {}", path.display()))?;
        let mut decoded = BASE64_STANDARD
            .decode(raw_str.trim())
            .context("master key file is not valid base64")?;
        raw_str.zeroize();
        if decoded.len() != 32 {
            let len = decoded.len();
            decoded.zeroize();
            return Err(anyhow!("master key file has invalid length {len}"));
        }
        let mut key = [0u8; 32];
        key.copy_from_slice(&decoded);
        decoded.zeroize();
        return Ok(key);
    }

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let key = generate_random_key()?;
    let mut encoded = BASE64_STANDARD.encode(key);
    fs::write(path, encoded.as_bytes())?;
    encoded.zeroize();
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jarvis-secrets-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn aes_256_gcm_round_trip_and_tamper_detection() {
        let key = generate_random_key().unwrap();
        let (nonce, ciphertext) =
            encrypt_secret(&key, "GEMINI_API_KEY", "AIzaSuperSecretValue12345").unwrap();
        assert_ne!(ciphertext, b"AIzaSuperSecretValue12345");

        // Round-trip succeeds with exact key + name (AAD)
        let decrypted = decrypt_secret(&key, "GEMINI_API_KEY", &nonce, &ciphertext).unwrap();
        assert_eq!(decrypted, "AIzaSuperSecretValue12345");

        // Tampering ciphertext fails authentication
        let mut tampered_ct = ciphertext.clone();
        tampered_ct[0] ^= 0xFF;
        assert!(decrypt_secret(&key, "GEMINI_API_KEY", &nonce, &tampered_ct).is_err());

        // Swapping AAD (secret name) fails authentication
        assert!(decrypt_secret(&key, "OTHER_KEY", &nonce, &ciphertext).is_err());

        // Tampering nonce fails authentication
        let mut tampered_nonce = nonce.clone();
        tampered_nonce[0] ^= 0x01;
        assert!(decrypt_secret(&key, "GEMINI_API_KEY", &tampered_nonce, &ciphertext).is_err());

        // Wrong key fails authentication
        let other_key = generate_random_key().unwrap();
        assert!(decrypt_secret(&other_key, "GEMINI_API_KEY", &nonce, &ciphertext).is_err());
    }

    #[test]
    fn masked_hint_and_name_validation() {
        assert_eq!(generate_masked_hint("AIzaSy123456789x2Q"), "AIza••••9x2Q");
        assert_eq!(generate_masked_hint("short9ch"), "••••••••");
        assert_eq!(generate_masked_hint("1234567890"), "1234••••7890");
        // Multi-byte UTF-8 safe
        assert_eq!(generate_masked_hint("🔑🔑🔑🔑middle🔐🔐🔐🔐"), "🔑🔑🔑🔑••••🔐🔐🔐🔐");

        assert!(validate_secret_name("GEMINI_API_KEY").is_ok());
        assert!(validate_secret_name("custom.key-1").is_ok());
        assert!(validate_secret_name("").is_err());
        assert!(validate_secret_name("bad name with spaces").is_err());
        assert!(validate_secret_name("bad/slash").is_err());
    }

    #[test]
    fn resolution_precedence_env_over_vault_over_dotenv() {
        let dir = temp_dir("precedence");
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let env_var_name = format!("JARVIS_TEST_PREC_{}", Uuid::new_v4().simple());

        let mut dotenv_map = HashMap::new();
        dotenv_map.insert(env_var_name.clone(), "from-dotenv-value".to_string());

        let key = generate_random_key().unwrap();
        let store = SecretStore::new_with_key(
            db,
            key,
            true,
            dir.join(".env"),
            dotenv_map,
        );

        // 1. Only dotenv present -> resolves from dotenv
        let r1 = store.resolve(&env_var_name).unwrap();
        assert_eq!(r1.source, "dotenv");
        assert_eq!(r1.value, "from-dotenv-value");

        // 2. Store in vault -> vault beats dotenv
        store
            .set_secret(&env_var_name, "from-vault-value", "custom", "test")
            .unwrap();
        let r2 = store.resolve(&env_var_name).unwrap();
        assert_eq!(r2.source, "vault");
        assert_eq!(r2.value, "from-vault-value");

        // 3. Set real process env var -> env beats vault
        std::env::set_var(&env_var_name, "from-process-env");
        let r3 = store.resolve(&env_var_name).unwrap();
        assert_eq!(r3.source, "env");
        assert_eq!(r3.value, "from-process-env");

        // Cleanup env var -> falls back to vault
        std::env::remove_var(&env_var_name);
        let r4 = store.resolve(&env_var_name).unwrap();
        assert_eq!(r4.source, "vault");
        assert_eq!(r4.value, "from-vault-value");

        // Delete from vault -> falls back to dotenv
        assert!(store.delete_secret(&env_var_name).unwrap());
        let r5 = store.resolve(&env_var_name).unwrap();
        assert_eq!(r5.source, "dotenv");
        assert_eq!(r5.value, "from-dotenv-value");

        redact::set_runtime_secrets(Vec::new());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dotenv_isolation_and_scrub_migration() {
        let dir = temp_dir("dotenv-migration");
        let dotenv_path = dir.join(".env");
        let non_secret_key = format!("JARVIS_TEST_PORTAL_URL_{}", Uuid::new_v4().simple());
        let secret_key_a = format!("JARVIS_TEST_API_KEY_{}", Uuid::new_v4().simple());
        let secret_key_b = format!("JARVIS_TEST_CUSTOM_SECRET_{}", Uuid::new_v4().simple());

        // Verify classification of real Jarvis env vars
        assert!(!is_sensitive_dotenv_key("TIMESHEET_URL", &[]));
        assert!(!is_sensitive_dotenv_key("JARVIS_COPILOT_MOCK", &[]));
        assert!(!is_sensitive_dotenv_key("GITHUB_REVIEW_REPO", &[]));
        assert!(!is_sensitive_dotenv_key("JARVIS_CDP_PORT", &[]));
        assert!(is_sensitive_dotenv_key("GEMINI_API_KEY", &[]));
        assert!(is_sensitive_dotenv_key("GITHUB_TOKEN", &[]));
        assert!(is_sensitive_dotenv_key("TEAMS_WEBHOOK_URL", &[]));
        assert!(is_sensitive_dotenv_key("JARVIS_API_TOKEN", &[]));
        assert!(is_sensitive_dotenv_key(
            "CUSTOM_LLM_AUTH",
            &["CUSTOM_LLM_AUTH".to_string()]
        ));

        let initial_dotenv = format!(
            "# Top comment\n{non_secret_key}=https://timesheet.corp.example\n{secret_key_a}=sk-live-secret-alpha-9999\n{secret_key_b}=custom-token-beta-8888\n# Footer comment\n"
        );
        fs::write(&dotenv_path, &initial_dotenv).unwrap();

        // Isolated loading sets non-secret in process env, keeps secrets out of std::env
        let isolated = load_non_sensitive_dotenv(&dotenv_path, &[]);
        assert_eq!(
            std::env::var(&non_secret_key).ok().as_deref(),
            Some("https://timesheet.corp.example")
        );
        assert!(
            std::env::var(&secret_key_a).is_err(),
            "secret key must NOT be injected into std::env"
        );
        assert!(
            std::env::var(&secret_key_b).is_err(),
            "secret key must NOT be injected into std::env"
        );
        assert_eq!(
            isolated.get(&secret_key_a).map(String::as_str),
            Some("sk-live-secret-alpha-9999")
        );
        assert_eq!(
            isolated.get(&secret_key_b).map(String::as_str),
            Some("custom-token-beta-8888")
        );

        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let key = generate_random_key().unwrap();
        let store = SecretStore::new_with_key(db, key, true, dotenv_path.clone(), isolated);

        // Pre-populate secret_key_b in vault to test skipping existing vault entries
        store
            .set_secret(&secret_key_b, "already-in-vault-val", "custom", "existing")
            .unwrap();

        assert_eq!(store.dotenv_migratable_keys(), vec![secret_key_a.clone()]);

        // Run migration with scrub_dotenv = true
        let res = store.import_dotenv(true, &[]).unwrap();
        assert_eq!(res.imported, vec![secret_key_a.clone()]);
        assert_eq!(res.skipped, vec![secret_key_b.clone()]);
        assert!(res.scrubbed_dotenv);

        // Verify vault now holds secret_key_a and preserved secret_key_b
        let resolved_a = store.resolve(&secret_key_a).unwrap();
        assert_eq!(resolved_a.source, "vault");
        assert_eq!(resolved_a.value, "sk-live-secret-alpha-9999");

        let resolved_b = store.resolve(&secret_key_b).unwrap();
        assert_eq!(resolved_b.source, "vault");
        assert_eq!(resolved_b.value, "already-in-vault-val");

        // Verify .env was safely scrubbed: non-secret & comments preserved, migrated secret cleared
        let after_dotenv = fs::read_to_string(&dotenv_path).unwrap();
        assert!(after_dotenv.contains("# Top comment"));
        assert!(after_dotenv.contains("# Footer comment"));
        assert!(after_dotenv.contains(&format!("{non_secret_key}=https://timesheet.corp.example")));
        assert!(after_dotenv.contains(MIGRATED_COMMENT));
        assert!(after_dotenv.contains(&format!("{secret_key_a}=")));
        assert!(!after_dotenv.contains("sk-live-secret-alpha-9999"));

        // Migratable count is now 0
        assert!(store.dotenv_migratable_keys().is_empty());

        std::env::remove_var(&non_secret_key);
        redact::set_runtime_secrets(Vec::new());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn voice_secret_keys_are_configured_scoped_and_isolated() {
        let cfg = JarvisConfig::default();
        let configured = collect_configured_secret_names(&cfg);
        for key in [
            "VOICE_AZURE_OPENAI_API_KEY",
            "VOICE_OPENAI_API_KEY",
            "VOICE_GEMINI_API_KEY",
            "VOICE_CUSTOM_API_KEY",
        ] {
            assert!(
                configured.iter().any(|k| k == key),
                "expected `{key}` in collect_configured_secret_names"
            );
            assert_eq!(infer_scope_for_key(key), "voice");
            assert_eq!(normalize_scope("voice"), "voice");
            assert!(is_sensitive_dotenv_key(key, &[]));
            let desc = default_description_for_key(key);
            assert!(!desc.is_empty());
            assert!(
                !desc.to_ascii_lowercase().contains("falls back"),
                "description for `{key}` must not mention fallback to chat LLM keys: `{desc}`"
            );
        }
    }
}
