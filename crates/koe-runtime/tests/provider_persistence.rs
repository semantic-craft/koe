#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/mod.rs"]
mod support;

use koe_runtime::KoeRuntime;
use serde_json::{json, Value};
use std::{fs, path::PathBuf};
use support::{dispatch, TestDir};
struct Sandbox(PathBuf, #[allow(dead_code)] TestDir);
impl Sandbox {
    fn new() -> Self {
        let dir = TestDir::new("koe-provider");
        Self(dir.0.clone(), dir)
    }
}
fn send(runtime: &mut KoeRuntime, command: Value) -> Value {
    dispatch(runtime, command, 100)
}
#[test]
fn non_sensitive_configuration_survives_restart() {
    let root = Sandbox::new();
    let mut runtime = KoeRuntime::open(&root.0).unwrap();
    let response = send(
        &mut runtime,
        json!({"type":"configure_provider","apiKey":"fixture-secret","model":"fixture-model","chatEndpoint":"http://127.0.0.1:9000/chat","asrEndpoint":"ws://127.0.0.1:9001/asr"}),
    );
    assert!(response["error"].is_null());
    drop(runtime);
    let runtime = KoeRuntime::open(&root.0).unwrap();
    assert_eq!(runtime.snapshot(100)["provider"]["model"], "fixture-model");
}
#[test]
fn explicit_clear_removes_active_credential() {
    let root = Sandbox::new();
    let mut runtime = KoeRuntime::open(&root.0).unwrap();
    send(
        &mut runtime,
        json!({"type":"configure_provider","apiKey":"fixture-secret","deepseekApiKey":"ds-fixture-secret","model":"deepseek-flash"}),
    );
    let response = send(&mut runtime, json!({"type":"clear_provider_credential"}));
    assert!(response["error"].is_null());
    assert_eq!(response["provider"]["qwenConfigured"], false);
    assert_eq!(response["provider"]["asrConfigured"], false);
    assert_eq!(response["provider"]["deepseekConfigured"], true);
    assert_eq!(response["provider"]["configured"], true);
    let ds_cleared = send(
        &mut runtime,
        json!({"type":"clear_provider_credential","provider":"deepseek"}),
    );
    assert!(ds_cleared["error"].is_null());
    assert_eq!(ds_cleared["provider"]["deepseekConfigured"], false);
    assert_eq!(ds_cleared["provider"]["configured"], false);
}

use koe_runtime::credentials::{CredentialError, CredentialStore};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
#[derive(Default)]
struct Vault {
    items: BTreeMap<String, String>,
    next: u64,
    legacy: Option<String>,
    fail_read: bool,
    fail_write: bool,
    fail_delete: bool,
    denied_deletes: std::collections::BTreeSet<String>,
    fail_authorize: bool,
    panic_after_create: bool,
    mismatch: bool,
    authorize_deletion: bool,
    authorized: Vec<Option<String>>,
}
#[derive(Clone, Default)]
struct Adapter(Arc<Mutex<Vault>>);
impl CredentialStore for Adapter {
    fn isolated(&self) -> bool {
        false
    }
    fn read(&mut self, reference: &str) -> Result<Option<String>, CredentialError> {
        let v = self.0.lock().unwrap();
        if v.fail_read {
            Err(CredentialError)
        } else if v.mismatch {
            Ok(Some("wrong-fixture".into()))
        } else {
            Ok(v.items.get(reference).cloned())
        }
    }
    fn prepare(&mut self, _secret: &str) -> Result<String, CredentialError> {
        let mut v = self.0.lock().unwrap();
        v.next += 1;
        Ok(format!("fixture-{}", v.next))
    }
    fn create(&mut self, reference: &str, secret: &str) -> Result<(), CredentialError> {
        let mut v = self.0.lock().unwrap();
        if v.fail_write {
            return Err(CredentialError);
        }
        v.items.insert(reference.into(), secret.into());
        if v.panic_after_create {
            drop(v);
            panic!("simulated termination after secure item creation");
        }
        Ok(())
    }
    fn delete(&mut self, reference: &str) -> Result<(), CredentialError> {
        let mut v = self.0.lock().unwrap();
        if v.fail_delete || v.denied_deletes.contains(reference) {
            return Err(CredentialError);
        }
        v.items.remove(reference);
        Ok(())
    }
    fn authorize(&mut self, reference: Option<&str>) -> Result<(), CredentialError> {
        let mut v = self.0.lock().unwrap();
        v.authorized.push(reference.map(str::to_owned));
        if v.fail_authorize {
            return Err(CredentialError);
        }
        if v.authorize_deletion {
            if let Some(reference) = reference {
                v.denied_deletes.remove(reference);
            }
        }
        if v.authorize_deletion && reference.is_some_and(|r| v.items.contains_key(r)) {
            v.fail_delete = false;
        }
        Ok(())
    }
    fn read_legacy(&mut self) -> Result<Option<String>, CredentialError> {
        let v = self.0.lock().unwrap();
        if v.fail_read {
            Err(CredentialError)
        } else {
            Ok(v.legacy.clone())
        }
    }
}
fn open(root: &Sandbox, adapter: &Adapter) -> KoeRuntime {
    KoeRuntime::open_with_credentials(&root.0, Box::new(adapter.clone())).unwrap()
}
fn configure(runtime: &mut KoeRuntime, key: &str) -> Value {
    send(
        runtime,
        json!({"type":"configure_provider","apiKey":key,"model":"fixture-model"}),
    )
}
#[test]
fn secure_credential_survives_restart_without_leaking() {
    let root = Sandbox::new();
    let adapter = Adapter::default();
    let mut runtime = open(&root, &adapter);
    assert!(configure(&mut runtime, "fixture-sensitive-value")["error"].is_null());
    drop(runtime);
    let runtime = open(&root, &adapter);
    let snapshot = runtime.snapshot(100);
    assert_eq!(snapshot["provider"]["qwenConfigured"], true);
    assert_eq!(snapshot["provider"]["asrConfigured"], true);
    assert!(!snapshot.to_string().contains("fixture-sensitive-value"));
    let leaked = ["workspace.db", "workspace.db-wal"].iter().any(|name| {
        fs::read(root.0.join(name))
            .map(|bytes| {
                bytes
                    .windows("fixture-sensitive-value".len())
                    .any(|w| w == b"fixture-sensitive-value")
            })
            .unwrap_or(false)
    });
    assert!(!leaked);
}
#[test]
fn storage_write_failure_does_not_replace_working_configuration() {
    let root = Sandbox::new();
    let adapter = Adapter::default();
    let mut runtime = open(&root, &adapter);
    configure(&mut runtime, "old-fixture");
    adapter.0.lock().unwrap().fail_write = true;
    let response = configure(&mut runtime, "new-fixture");
    assert!(!response["error"].is_null());
    drop(runtime);
    adapter.0.lock().unwrap().fail_write = false;
    let runtime = open(&root, &adapter);
    assert_eq!(runtime.snapshot(100)["provider"]["qwenConfigured"], true);
    assert!(adapter
        .0
        .lock()
        .unwrap()
        .items
        .values()
        .any(|v| v == "old-fixture"));
}
#[test]
fn read_failure_is_distinct_from_missing_and_blocks_overwrite() {
    let root = Sandbox::new();
    let adapter = Adapter::default();
    adapter.0.lock().unwrap().fail_read = true;
    let mut runtime = open(&root, &adapter);
    assert_eq!(
        runtime.snapshot(100)["provider"]["credentialState"],
        "unavailable"
    );
    assert!(!configure(&mut runtime, "new-fixture")["error"].is_null());
    assert!(adapter.0.lock().unwrap().items.is_empty());
}
#[test]
fn clear_tombstone_survives_delete_failure_and_legacy_cannot_resurrect() {
    let root = Sandbox::new();
    let adapter = Adapter::default();
    adapter.0.lock().unwrap().legacy =
        Some(r#"{"qwen":"old-fixture","doubao":"preserve-fixture"}"#.into());
    let mut runtime = open(&root, &adapter);
    assert_eq!(runtime.snapshot(100)["provider"]["qwenConfigured"], true);
    assert_eq!(runtime.snapshot(100)["provider"]["asrConfigured"], true);
    adapter.0.lock().unwrap().fail_delete = true;
    let response = send(&mut runtime, json!({"type":"clear_provider_credential"}));
    assert_eq!(response["provider"]["qwenConfigured"], false);
    assert!(!response["error"].is_null());
    drop(runtime);
    adapter.0.lock().unwrap().fail_delete = false;
    let runtime = open(&root, &adapter);
    assert_eq!(runtime.snapshot(100)["provider"]["qwenConfigured"], false);
    assert!(adapter.0.lock().unwrap().items.is_empty());
    assert!(adapter
        .0
        .lock()
        .unwrap()
        .legacy
        .as_ref()
        .unwrap()
        .contains("preserve-fixture"));
}
#[test]
fn metadata_failure_keeps_old_reference_and_discards_uncommitted_secret() {
    let root = Sandbox::new();
    let adapter = Adapter::default();
    let mut runtime = open(&root, &adapter);
    send(
        &mut runtime,
        json!({"type":"create_note","title":"Persistence fixture","text":"A stored record."}),
    );
    configure(&mut runtime, "old-fixture");
    let block = koe_client_base::fault_injection::arm_persistent_fs_fault(
        koe_client_base::fault_injection::FsFaultPoint::AtomicRename,
        "simulated blocked storage",
    );
    let response = configure(&mut runtime, "new-fixture");
    assert!(!response["error"].is_null());
    assert_eq!(response["provider"]["qwenConfigured"], true);
    assert_eq!(
        adapter
            .0
            .lock()
            .unwrap()
            .items
            .values()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["old-fixture"]
    );
    drop(block);
    drop(runtime);
    let runtime = open(&root, &adapter);
    assert_eq!(runtime.snapshot(100)["provider"]["qwenConfigured"], true);
}
#[test]
fn readback_mismatch_does_not_publish_or_keep_new_secret() {
    let root = Sandbox::new();
    let adapter = Adapter::default();
    let mut runtime = open(&root, &adapter);
    adapter.0.lock().unwrap().mismatch = true;
    assert!(!configure(&mut runtime, "new-fixture")["error"].is_null());
    assert_eq!(runtime.snapshot(100)["provider"]["qwenConfigured"], false);
    assert!(adapter.0.lock().unwrap().items.is_empty());
}
#[test]
fn missing_saved_item_never_falls_back_to_legacy() {
    let root = Sandbox::new();
    let adapter = Adapter::default();
    let mut runtime = open(&root, &adapter);
    configure(&mut runtime, "new-fixture");
    drop(runtime);
    {
        let mut v = adapter.0.lock().unwrap();
        v.items.clear();
        v.legacy = Some(r#"{"qwen":"old-fixture"}"#.into());
    }
    let runtime = open(&root, &adapter);
    assert_eq!(
        runtime.snapshot(100)["provider"]["credentialState"],
        "missing_saved"
    );
    assert_eq!(runtime.snapshot(100)["provider"]["qwenConfigured"], false);
}
#[test]
fn configuration_only_update_keeps_secret_and_endpoint_reset_is_explicit() {
    let root = Sandbox::new();
    let adapter = Adapter::default();
    let mut runtime = open(&root, &adapter);
    configure(&mut runtime, "fixture-secret");
    let response = send(
        &mut runtime,
        json!({"type":"configure_provider","model":"updated-model","chatEndpoint":"http://127.0.0.1:9000/chat"}),
    );
    assert!(response["error"].is_null());
    assert_eq!(response["provider"]["configured"], true);
    let response = send(
        &mut runtime,
        json!({"type":"configure_provider","model":"updated-model","chatEndpoint":""}),
    );
    assert_eq!(
        response["provider"]["chatEndpoint"],
        "https://api.deepseek.com/chat/completions"
    );
    assert_eq!(response["provider"]["llmProvider"], "deepseek");
    drop(runtime);
    let runtime = open(&root, &adapter);
    assert_eq!(runtime.snapshot(100)["provider"]["model"], "updated-model");
    assert_eq!(adapter.0.lock().unwrap().items.len(), 1);
}
#[test]
fn endpoint_embedded_secrets_are_rejected_before_any_storage_write() {
    let root = Sandbox::new();
    let adapter = Adapter::default();
    let mut runtime = open(&root, &adapter);
    for endpoint in [
        "https://user:secret@example.org/chat",
        "https://example.org/chat?token=secret",
        "https://example.org/chat#secret",
    ] {
        let response = send(
            &mut runtime,
            json!({"type":"configure_provider","model":"fixture","apiKey":"new-fixture","chatEndpoint":endpoint}),
        );
        assert!(!response["error"].is_null());
    }
    assert!(adapter.0.lock().unwrap().items.is_empty());
    assert_eq!(runtime.store_state().revision, 0);
}
#[test]
fn replacement_cleanup_is_retried_without_losing_current_secret() {
    let root = Sandbox::new();
    let adapter = Adapter::default();
    let mut runtime = open(&root, &adapter);
    configure(&mut runtime, "old-fixture");
    adapter.0.lock().unwrap().fail_delete = true;
    let response = configure(&mut runtime, "new-fixture");
    assert!(!response["error"].is_null());
    assert_eq!(response["provider"]["qwenConfigured"], true);
    drop(runtime);
    adapter.0.lock().unwrap().fail_delete = false;
    let runtime = open(&root, &adapter);
    assert_eq!(runtime.snapshot(100)["provider"]["qwenConfigured"], true);
    assert_eq!(
        adapter
            .0
            .lock()
            .unwrap()
            .items
            .values()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["new-fixture"]
    );
}

#[test]
fn isolated_cli_does_not_acknowledge_deletion_of_system_items() {
    let root = Sandbox::new();
    let adapter = Adapter::default();
    let mut runtime = open(&root, &adapter);
    configure(&mut runtime, "old-fixture");
    adapter.0.lock().unwrap().fail_delete = true;
    configure(&mut runtime, "new-fixture");
    drop(runtime);
    let isolated = KoeRuntime::open(&root.0).unwrap();
    assert!(!isolated.snapshot(100)["provider"]["qwenConfigured"]
        .as_bool()
        .unwrap());
    drop(isolated);
    adapter.0.lock().unwrap().fail_delete = false;
    let runtime = open(&root, &adapter);
    assert_eq!(runtime.snapshot(100)["provider"]["qwenConfigured"], true);
    assert_eq!(
        adapter
            .0
            .lock()
            .unwrap()
            .items
            .values()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["new-fixture"]
    );
}

#[cfg(unix)]
#[test]
fn uncertain_clear_requires_reopen_and_retry_cannot_restore_old_secret() {
    let root = Sandbox::new();
    let adapter = Adapter::default();
    let mut runtime = open(&root, &adapter);
    configure(&mut runtime, "old-fixture");
    let fault = koe_client_base::fault_injection::arm_fs_fault(
        koe_client_base::fault_injection::FsFaultPoint::StoreDirSync,
        0,
        "simulated dir sync failure",
    );
    let response = send(&mut runtime, json!({"type":"clear_provider_credential"}));
    drop(fault);
    assert!(response["error"]
        .as_str()
        .unwrap()
        .contains("无法确认保存结果"));
    let retried = send(&mut runtime, json!({"type":"retry_provider_credentials"}));
    assert_eq!(retried["provider"]["configured"], false);
    assert_eq!(retried["provider"]["credentialState"], "reopen_required");
    drop(runtime);
    let runtime = open(&root, &adapter);
    assert_eq!(
        runtime.snapshot(100)["provider"]["credentialState"],
        "cleared"
    );
}

#[test]
fn retired_credential_authorization_cases() {
    enum Case {
        ClearRetryAuthorizesOnlyRetired,
        CleanupAdvancesPastDeleted,
        FailedAuthKeepsCurrentCredential,
    }
    for case in [
        Case::ClearRetryAuthorizesOnlyRetired,
        Case::CleanupAdvancesPastDeleted,
        Case::FailedAuthKeepsCurrentCredential,
    ] {
        let root = Sandbox::new();
        let adapter = Adapter::default();
        let mut runtime = open(&root, &adapter);
        match case {
            Case::ClearRetryAuthorizesOnlyRetired => {
                configure(&mut runtime, "old-fixture");
                {
                    let mut v = adapter.0.lock().unwrap();
                    v.fail_delete = true;
                    v.authorize_deletion = true;
                }
                let cleared = send(&mut runtime, json!({"type":"clear_provider_credential"}));
                assert!(!cleared["error"].is_null());
                let response = send(
                    &mut runtime,
                    json!({"type":"retry_provider_credentials","authorize":true}),
                );
                assert!(response["error"].is_null());
                assert_eq!(response["provider"]["configured"], false);
                let v = adapter.0.lock().unwrap();
                assert!(v.items.is_empty());
                assert_eq!(v.authorized, vec![Some("fixture-1".into())]);
            }
            Case::CleanupAdvancesPastDeleted => {
                configure(&mut runtime, "first-fixture");
                adapter.0.lock().unwrap().fail_delete = true;
                configure(&mut runtime, "second-fixture");
                configure(&mut runtime, "third-fixture");
                {
                    let mut v = adapter.0.lock().unwrap();
                    v.fail_delete = false;
                    v.denied_deletes.insert("fixture-2".into());
                    v.authorize_deletion = true;
                }
                send(&mut runtime, json!({"type":"retry_provider_credentials"}));
                let response = send(
                    &mut runtime,
                    json!({"type":"retry_provider_credentials","authorize":true}),
                );
                assert!(response["error"].is_null());
                assert_eq!(
                    adapter.0.lock().unwrap().authorized,
                    vec![Some("fixture-2".into())]
                );
                assert_eq!(
                    adapter
                        .0
                        .lock()
                        .unwrap()
                        .items
                        .values()
                        .cloned()
                        .collect::<Vec<_>>(),
                    vec!["third-fixture"]
                );
            }
            Case::FailedAuthKeepsCurrentCredential => {
                configure(&mut runtime, "first-fixture");
                {
                    let mut v = adapter.0.lock().unwrap();
                    v.fail_delete = true;
                    v.fail_authorize = true;
                }
                configure(&mut runtime, "second-fixture");
                let response = send(
                    &mut runtime,
                    json!({"type":"retry_provider_credentials","authorize":true}),
                );
                assert!(!response["error"].is_null());
                assert_eq!(response["provider"]["qwenConfigured"], true);
                assert_eq!(response["provider"]["credentialState"], "ready");
            }
        }
    }
}

#[test]
fn pending_orphan_delete_failure_retries_with_explicit_authorization() {
    let root = Sandbox::new();
    let adapter = Adapter::default();
    let mut runtime = open(&root, &adapter);
    configure(&mut runtime, "old-fixture");
    adapter.0.lock().unwrap().panic_after_create = true;
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        configure(&mut runtime, "new-fixture");
    }));
    assert!(crashed.is_err());
    {
        let mut v = adapter.0.lock().unwrap();
        v.panic_after_create = false;
        assert_eq!(
            v.items.get("fixture-2").map(String::as_str),
            Some("new-fixture")
        );
        v.denied_deletes.insert("fixture-2".into());
        v.authorize_deletion = true;
    }
    let mut runtime = open(&root, &adapter);
    assert_eq!(runtime.snapshot(100)["provider"]["qwenConfigured"], true);
    let response = send(
        &mut runtime,
        json!({"type":"retry_provider_credentials","authorize":true}),
    );
    assert!(response["error"].is_null());
    assert_eq!(response["provider"]["qwenConfigured"], true);
    let v = adapter.0.lock().unwrap();
    assert_eq!(v.authorized, vec![Some("fixture-2".into())]);
    assert_eq!(
        v.items.values().cloned().collect::<Vec<_>>(),
        vec!["old-fixture"]
    );
}

/// Secure storage shared by several workspaces through one file, so a child
/// process can be killed between item creation and the workspace commit.
#[cfg(unix)]
#[derive(Clone)]
struct FileVault {
    path: PathBuf,
    kill_on_create: bool,
}
#[cfg(unix)]
impl FileVault {
    fn load(&self) -> Value {
        fs::read_to_string(&self.path)
            .map(|raw| serde_json::from_str(&raw).unwrap())
            .unwrap_or_else(|_| json!({"items":{},"next":0}))
    }
    fn save(&self, value: &Value) {
        use std::io::Write;
        let mut file = fs::File::create(&self.path).unwrap();
        file.write_all(value.to_string().as_bytes()).unwrap();
        file.sync_all().unwrap();
    }
    fn items(&self) -> BTreeMap<String, String> {
        serde_json::from_value(self.load()["items"].clone()).unwrap()
    }
    fn insert(&mut self, reference: &str, secret: &str) {
        let mut value = self.load();
        value["items"][reference] = json!(secret);
        self.save(&value);
        if self.kill_on_create {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &std::process::id().to_string()])
                .status();
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
    }
}
#[cfg(unix)]
impl CredentialStore for FileVault {
    fn isolated(&self) -> bool {
        false
    }
    fn read(&mut self, reference: &str) -> Result<Option<String>, CredentialError> {
        Ok(self.items().get(reference).cloned())
    }
    fn prepare(&mut self, _secret: &str) -> Result<String, CredentialError> {
        let mut value = self.load();
        let next = value["next"].as_u64().unwrap() + 1;
        value["next"] = json!(next);
        self.save(&value);
        Ok(format!("vault-{next}"))
    }
    fn create(&mut self, reference: &str, secret: &str) -> Result<(), CredentialError> {
        self.insert(reference, secret);
        Ok(())
    }
    fn delete(&mut self, reference: &str) -> Result<(), CredentialError> {
        let mut value = self.load();
        value["items"].as_object_mut().unwrap().remove(reference);
        self.save(&value);
        Ok(())
    }
    fn read_legacy(&mut self) -> Result<Option<String>, CredentialError> {
        Ok(self.load()["engines-v1"].as_str().map(str::to_owned))
    }
}

#[cfg(unix)]
fn saved_reference(root: &Sandbox) -> String {
    let store = koe_client_services::product_store::ProductStore::open(&root.0).unwrap();
    let value: Value = serde_json::from_str(&store.export_json().unwrap()).unwrap();
    value["provider"]["credential"]["reference"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[cfg(unix)]
#[test]
fn real_sigkill_after_create_reclaims_orphan_without_touching_other_workspace_or_legacy() {
    const TEST: &str =
        "real_sigkill_after_create_reclaims_orphan_without_touching_other_workspace_or_legacy";
    if let Ok(workspace) = std::env::var("KOE_TEST_CRASH_WORKSPACE") {
        let vault = FileVault {
            path: std::env::var("KOE_TEST_CRASH_VAULT").unwrap().into(),
            kill_on_create: true,
        };
        let mut runtime =
            KoeRuntime::open_with_credentials(PathBuf::from(workspace), Box::new(vault)).unwrap();
        if let Ok(key) = std::env::var("KOE_TEST_CRASH_KEY") {
            configure(&mut runtime, &key);
        }
        return;
    }
    use std::os::unix::process::ExitStatusExt;
    let vault_dir = Sandbox::new();
    let vault = FileVault {
        path: vault_dir.0.join("vault.json"),
        kill_on_create: false,
    };
    let (ws_a, ws_b, ws_c) = (Sandbox::new(), Sandbox::new(), Sandbox::new());
    for (root, key) in [(&ws_a, "old-secret"), (&ws_b, "b-secret")] {
        let mut runtime =
            KoeRuntime::open_with_credentials(&root.0, Box::new(vault.clone())).unwrap();
        assert!(configure(&mut runtime, key)["error"].is_null());
    }
    let legacy = r#"{"qwen":"legacy-secret","doubao":"legacy-doubao"}"#;
    let mut value = vault.load();
    value["engines-v1"] = json!(legacy);
    vault.save(&value);
    let (ref_a, ref_b) = (saved_reference(&ws_a), saved_reference(&ws_b));
    let workspace_b = fs::read(ws_b.0.join("workspace.db")).unwrap();
    let crash = |root: &Sandbox, key: Option<&str>| {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([TEST, "--exact", "--nocapture", "--test-threads=1"])
            .env("KOE_TEST_CRASH_WORKSPACE", &root.0)
            .env("KOE_TEST_CRASH_VAULT", &vault.path);
        if let Some(key) = key {
            child.env("KOE_TEST_CRASH_KEY", key);
        }
        let status = child.status().unwrap();
        assert_eq!(status.signal(), Some(libc::SIGKILL), "{status:?}");
    };
    crash(&ws_a, Some("new-secret"));
    crash(&ws_c, None);
    let orphaned = vault.items();
    assert!(orphaned.values().any(|v| v == "new-secret"));
    assert_eq!(
        orphaned.values().filter(|v| *v == "legacy-secret").count(),
        1
    );

    for root in [&ws_a, &ws_c] {
        let runtime = KoeRuntime::open_with_credentials(&root.0, Box::new(vault.clone())).unwrap();
        let snapshot = runtime.snapshot(100);
        assert_eq!(snapshot["provider"]["qwenConfigured"], true, "{snapshot}");
        assert_eq!(snapshot["provider"]["asrConfigured"], true, "{snapshot}");
        assert!(snapshot["error"].is_null(), "{snapshot}");
    }
    let ref_c = saved_reference(&ws_c);
    let expected = BTreeMap::from([
        (ref_a.clone(), "old-secret".to_owned()),
        (ref_b, "b-secret".to_owned()),
        (ref_c, "legacy-secret".to_owned()),
    ]);
    assert_eq!(vault.items(), expected);
    assert_eq!(saved_reference(&ws_a), ref_a);
    assert_eq!(
        fs::read(ws_b.0.join("workspace.db")).unwrap(),
        workspace_b
    );
    assert_eq!(vault.load()["engines-v1"], json!(legacy));
}

#[test]
fn dual_provider_credentials_and_hybrid_qwen_deepseek_config_persist_independently() {
    let root = Sandbox::new();
    let vault = Adapter::default();
    let mut runtime = KoeRuntime::open_with_credentials(&root.0, Box::new(vault.clone())).unwrap();

    let initial = runtime.snapshot(100);
    assert_eq!(initial["provider"]["model"], "deepseek-flash");
    assert_eq!(initial["provider"]["asrModel"], "qwen-audio-3.1-asr-flash-streaming");
    assert_eq!(initial["provider"]["asrProvider"], "qwen");
    assert_eq!(initial["provider"]["llmProvider"], "deepseek");
    assert_eq!(initial["provider"]["chatEndpoint"], "https://api.deepseek.com/chat/completions");
    assert_eq!(initial["provider"]["enableThinking"], false);
    assert_eq!(initial["provider"]["asrIsRealtime"], true);

    let saved = send(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "apiKey": "qwen-secret-key",
            "deepseekApiKey": "deepseek-secret-key",
            "asrProvider": "qwen",
            "asrModel": "qwen-audio-3.1-asr-flash-streaming",
            "llmProvider": "deepseek",
            "model": "deepseek-flash",
            "enableThinking": true,
            "qwenWorkspaceId": "ws-bj-123"
        }),
    );
    assert!(saved["error"].is_null(), "{saved}");
    assert_eq!(saved["provider"]["qwenConfigured"], true);
    assert_eq!(saved["provider"]["deepseekConfigured"], true);
    assert_eq!(saved["provider"]["asrConfigured"], true);
    assert_eq!(saved["provider"]["configured"], true);
    assert_eq!(saved["provider"]["asrEndpoint"], "wss://ws-bj-123.cn-beijing.maas.aliyuncs.com/api-ws/v1/inference");
    assert_eq!(saved["provider"]["chatEndpoint"], "https://api.deepseek.com/chat/completions");
    assert_eq!(saved["provider"]["enableThinking"], true);
    assert_eq!(saved["provider"]["qwenWorkspaceId"], "ws-bj-123");
    drop(runtime);

    let mut reopened = KoeRuntime::open_with_credentials(&root.0, Box::new(vault.clone())).unwrap();
    let snap = reopened.snapshot(101);
    assert_eq!(snap["provider"]["qwenConfigured"], true);
    assert_eq!(snap["provider"]["deepseekConfigured"], true);
    assert_eq!(snap["provider"]["llmProvider"], "deepseek");
    assert_eq!(snap["provider"]["model"], "deepseek-flash");
    assert_eq!(snap["provider"]["enableThinking"], true);

    let cleared_ds = send(
        &mut reopened,
        json!({"type": "clear_provider_credential", "provider": "deepseek"}),
    );
    assert!(cleared_ds["error"].is_null(), "{cleared_ds}");
    assert_eq!(cleared_ds["provider"]["qwenConfigured"], true);
    assert_eq!(cleared_ds["provider"]["deepseekConfigured"], false);
    assert_eq!(cleared_ds["provider"]["deepseekCredentialState"], "cleared");
    assert_eq!(cleared_ds["provider"]["asrConfigured"], true);
    assert_eq!(cleared_ds["provider"]["configured"], false);

    let ft_snap = send(
        &mut reopened,
        json!({
            "type": "configure_provider",
            "deepseekApiKey": "deepseek-secret-key-2",
            "asrProvider": "qwen",
            "asrModel": "qwen-audio-3.1-asr-flash-filetrans",
            "llmProvider": "deepseek",
            "model": "deepseek-v4-pro",
            "qwenWorkspaceId": "ws-bj-123"
        }),
    );
    assert!(ft_snap["error"].is_null(), "{ft_snap}");
    assert_eq!(ft_snap["provider"]["asrIsRealtime"], false);
    assert_eq!(
        ft_snap["provider"]["asrEndpoint"],
        "https://ws-bj-123.cn-beijing.maas.aliyuncs.com/api/v1/services/audio/asr/transcription"
    );
    assert_eq!(
        ft_snap["provider"]["chatEndpoint"],
        "https://api.deepseek.com/chat/completions"
    );
    assert_eq!(ft_snap["provider"]["model"], "deepseek-v4-pro");
    assert_eq!(ft_snap["provider"]["configured"], true);
}

#[test]
fn non_realtime_deepseek_asr_defers_live_capture_and_transcribes_saved_audio() {
    use std::io::{Read, Write};
    use std::time::{Duration, Instant};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1/tools/asr", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut buf).unwrap();
            assert!(n > 0);
            raw.extend_from_slice(&buf[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head = String::from_utf8_lossy(&raw[..header_end]);
        let cl = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while raw.len() < header_end + cl {
            let n = stream.read(&mut buf).unwrap();
            assert!(n > 0);
            raw.extend_from_slice(&buf[..n]);
        }
        let body = json!({"text": "DeepSeek 静音切段转写结果"}).to_string();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
    });

    let root = Sandbox::new();
    let mut runtime = KoeRuntime::open(&root.0).unwrap();
    send(&mut runtime, json!({"type": "set_meeting_audio_policy", "policy": "cloud_allowed"}));
    send(&mut runtime, json!({"type": "configure_speech", "engine": "cloud"}));
    let cfg = send(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "deepseekApiKey": "ds-live-test",
            "asrProvider": "deepseek",
            "asrEndpoint": endpoint,
            "llmProvider": "deepseek",
            "model": "deepseek-flash"
        }),
    );
    assert!(cfg["error"].is_null(), "{cfg}");
    assert_eq!(cfg["provider"]["asrIsRealtime"], false);

    let started = send(&mut runtime, json!({"type": "start_microphone", "inputId": ""}));
    assert!(started["error"].is_null(), "{started}");
    let rec_id = started["microphone"]["recordId"].as_str().unwrap().to_owned();
    let sess_id = started["microphone"]["sessionId"].as_str().unwrap().to_owned();
    send(
        &mut runtime,
        json!({"type": "microphone_started", "recordId": rec_id, "sessionId": sess_id, "lane": "microphone", "sampleRate": 16000}),
    );
    let samples = vec![1000i16; 8000];
    let r1 = runtime.ingest_microphone_pcm(koe_runtime::MicrophonePcmChunk {
        record_id: &rec_id,
        session_id: &sess_id,
        lane: "microphone",
        sequence: 0,
        samples: &samples,
        timing: None,
        last_projected_now_sec: 0,
        now: 100,
    });
    assert_eq!(r1.status, koe_runtime::PcmIngestStatus::Accepted);
    let cap_snap = runtime.snapshot(100);
    assert!(cap_snap["liveCaption"]["status"].as_str().unwrap().contains("非实时"));
    send(&mut runtime, json!({"type": "stop_microphone"}));
    send(
        &mut runtime,
        json!({"type": "microphone_stopped", "recordId": rec_id, "sessionId": sess_id, "lane": "microphone", "sequence": 1}),
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut transcribed = false;
    while Instant::now() < deadline {
        runtime.poll_timers(50, 105);
        if runtime
            .record(&rec_id)
            .is_some_and(|r| r.aggregate.spine.iter().any(|s| s.text == "DeepSeek 静音切段转写结果"))
        {
            transcribed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(transcribed, "deferred DeepSeek ASR must transcribe saved audio after capture ends");
    server.join().unwrap();
}

#[test]
fn dual_key_retry_authorizes_both_slots_and_custom_provider_validation_is_strict() {
    let root = Sandbox::new();
    let vault = Adapter::default();
    let mut runtime = KoeRuntime::open_with_credentials(&root.0, Box::new(vault.clone())).unwrap();

    let saved = send(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "apiKey": "qwen-secret",
            "deepseekApiKey": "deepseek-secret",
            "asrProvider": "deepseek",
            "asrModel": "",
            "llmProvider": "deepseek",
            "model": "deepseek-flash"
        }),
    );
    assert!(saved["error"].is_null(), "{saved}");

    let back_to_qwen = send(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "asrProvider": "qwen",
            "asrModel": "",
            "llmProvider": "deepseek",
            "model": "deepseek-v4-pro"
        }),
    );
    assert!(back_to_qwen["error"].is_null(), "{back_to_qwen}");
    assert_eq!(
        back_to_qwen["provider"]["asrModel"],
        "qwen-audio-3.1-asr-flash-streaming"
    );

    let bad_custom = send(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "llmProvider": "custom",
            "model": "ollama-qwen",
            "chatEndpoint": ""
        }),
    );
    assert!(
        bad_custom["error"]
            .as_str()
            .is_some_and(|e| e.contains("对话接口地址")),
        "{bad_custom}"
    );

    let custom_path_trick = send(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "model": "custom-model",
            "chatEndpoint": "https://proxy.example.com/api.deepseek.com/chat/completions"
        }),
    );
    assert!(custom_path_trick["error"].is_null(), "{custom_path_trick}");
    assert_eq!(custom_path_trick["provider"]["llmProvider"], "custom");
    drop(runtime);

    vault.0.lock().unwrap().fail_read = true;
    let mut locked = KoeRuntime::open_with_credentials(&root.0, Box::new(vault.clone())).unwrap();
    let locked_snap = locked.snapshot(101);
    assert_eq!(locked_snap["provider"]["credentialState"], "unavailable");
    assert_eq!(
        locked_snap["provider"]["deepseekCredentialState"],
        "unavailable"
    );

    vault.0.lock().unwrap().fail_read = false;
    let retried = send(
        &mut locked,
        json!({"type": "retry_provider_credentials", "authorize": true}),
    );
    assert!(retried["error"].is_null(), "{retried}");
    assert_eq!(retried["provider"]["qwenConfigured"], true);
    assert_eq!(retried["provider"]["deepseekConfigured"], true);
    let authorized = vault.0.lock().unwrap().authorized.clone();
    assert_eq!(
        authorized.len(),
        2,
        "expected both Qwen and DeepSeek references to be authorized in one retry, got: {authorized:?}"
    );
}

#[test]
fn deepseek_only_queued_work_holds_keep_awake() {
    let root = Sandbox::new();
    let mut runtime = KoeRuntime::open(&root.0).unwrap();
    send(
        &mut runtime,
        json!({"type": "set_meeting_audio_policy", "policy": "cloud_allowed"}),
    );
    send(&mut runtime, json!({"type": "configure_speech", "engine": "cloud"}));
    let cfg = send(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "deepseekApiKey": "ds-only-key",
            "asrProvider": "deepseek",
            "asrEndpoint": "https://api.deepseek.com/v1/tools/asr",
            "llmProvider": "deepseek",
            "model": "deepseek-flash"
        }),
    );
    assert!(cfg["error"].is_null(), "{cfg}");
    assert_eq!(cfg["provider"]["qwenConfigured"], false);
    assert_eq!(cfg["provider"]["deepseekConfigured"], true);

    let started = send(&mut runtime, json!({"type": "start_microphone", "inputId": ""}));
    let rec_id = started["microphone"]["recordId"].as_str().unwrap().to_owned();
    let sess_id = started["microphone"]["sessionId"].as_str().unwrap().to_owned();
    send(
        &mut runtime,
        json!({"type": "microphone_started", "recordId": rec_id, "sessionId": sess_id, "lane": "microphone", "sampleRate": 16000}),
    );
    let _ = runtime.ingest_microphone_pcm(koe_runtime::MicrophonePcmChunk {
        record_id: &rec_id,
        session_id: &sess_id,
        lane: "microphone",
        sequence: 0,
        samples: &[800i16; 4000],
        timing: None,
        last_projected_now_sec: 0,
        now: 100,
    });
    send(&mut runtime, json!({"type": "stop_microphone"}));
    let after_stop = send(
        &mut runtime,
        json!({"type": "microphone_stopped", "recordId": rec_id, "sessionId": sess_id, "lane": "microphone", "sequence": 1}),
    );
    assert_eq!(
        after_stop["lifecycle"]["keepAwake"], true,
        "DeepSeek-only queued auto_transcribe must hold keepAwake: {after_stop}"
    );
}

#[test]
fn legacy_qwen_llm_workspace_migrates_to_deepseek_flash_while_preserving_qwen_asr() {
    let root = Sandbox::new();
    let vault = Adapter::default();
    let mut initial = open(&root, &vault);
    let _ = send(
        &mut initial,
        json!({
            "type": "configure_provider",
            "apiKey": "qwen-asr-key",
            "deepseekApiKey": "deepseek-llm-key",
            "asrProvider": "qwen",
            "asrModel": "qwen-audio-3.1-asr-flash-message",
            "qwenWorkspaceId": "ws-bj-legacy",
            "llmProvider": "deepseek",
            "model": "deepseek-flash"
        }),
    );
    drop(initial);

    let mut disk: Value = {
        let store = koe_client_services::product_store::ProductStore::open(&root.0).unwrap();
        serde_json::from_str(&store.export_json().unwrap()).unwrap()
    };
    disk["provider"]["llm_provider"] = json!("qwen");
    disk["provider"]["model"] = json!("qwen3.8-flash");
    disk["provider"]["chat_endpoint"] =
        json!("https://ws-bj-legacy.cn-beijing.maas.aliyuncs.com/compatible-mode/v1/chat/completions");
    for name in [
        "workspace.db",
        "workspace.db-wal",
        "workspace.db-shm",
        "product-workspace.json.bak",
    ] {
        let _ = fs::remove_file(root.0.join(name));
    }
    let path = root.0.join("product-workspace.json");
    fs::write(&path, serde_json::to_string(&disk).unwrap()).unwrap();

    let reopened = open(&root, &vault);
    let snap = reopened.snapshot(200);
    assert_eq!(snap["provider"]["llmProvider"], "deepseek");
    assert_eq!(snap["provider"]["model"], "deepseek-flash");
    assert_eq!(
        snap["provider"]["chatEndpoint"],
        "https://api.deepseek.com/chat/completions"
    );
    assert_eq!(snap["provider"]["asrProvider"], "qwen");
    assert_eq!(
        snap["provider"]["asrModel"],
        "qwen-audio-3.1-asr-flash-message"
    );
    assert_eq!(
        snap["provider"]["asrEndpoint"],
        "wss://ws-bj-legacy.cn-beijing.maas.aliyuncs.com/api-ws/v1/inference"
    );
    assert_eq!(snap["provider"]["qwenConfigured"], true);
    assert_eq!(snap["provider"]["deepseekConfigured"], true);
    assert_eq!(snap["provider"]["asrConfigured"], true);
    assert_eq!(snap["provider"]["configured"], true);
    drop(reopened);

    disk["provider"]
        .as_object_mut()
        .unwrap()
        .remove("llm_provider");
    disk["provider"]["model"] = json!("qwen-plus");
    disk["provider"]["chat_endpoint"] =
        json!("https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions");
    for name in [
        "workspace.db",
        "workspace.db-wal",
        "workspace.db-shm",
        "product-workspace.json.bak",
    ] {
        let _ = fs::remove_file(root.0.join(name));
    }
    fs::write(&path, serde_json::to_string(&disk).unwrap()).unwrap();

    let pre_v25 = open(&root, &vault);
    let snap2 = pre_v25.snapshot(201);
    assert_eq!(snap2["provider"]["llmProvider"], "deepseek");
    assert_eq!(snap2["provider"]["model"], "deepseek-flash");
    assert_eq!(
        snap2["provider"]["chatEndpoint"],
        "https://api.deepseek.com/chat/completions"
    );
    assert_eq!(snap2["provider"]["asrProvider"], "qwen");
    drop(pre_v25);

    disk["provider"]["llm_provider"] = json!("   ");
    disk["provider"]["model"] = json!("qwen-plus");
    disk["provider"]["chat_endpoint"] =
        json!("https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions");
    fs::write(&path, serde_json::to_string(&disk).unwrap()).unwrap();

    let blank_provider = open(&root, &vault);
    let snap3 = blank_provider.snapshot(202);
    assert_eq!(snap3["provider"]["llmProvider"], "deepseek");
    assert_eq!(snap3["provider"]["model"], "deepseek-flash");
    assert_eq!(
        snap3["provider"]["chatEndpoint"],
        "https://api.deepseek.com/chat/completions"
    );
    assert_eq!(snap3["provider"]["asrProvider"], "qwen");
}

#[test]
fn qwen_llm_is_rejected_and_qwen_workspace_id_only_affects_asr_endpoint() {
    let root = Sandbox::new();
    let vault = Adapter::default();
    let mut runtime = open(&root, &vault);

    let rejected = send(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "llmProvider": "qwen",
            "model": "qwen3.8-flash"
        }),
    );
    assert!(
        rejected["error"].as_str().is_some(),
        "Qwen LLM must be rejected now that Qwen is ASR-only: {rejected}"
    );

    let updated = send(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "apiKey": "qwen-asr-key",
            "deepseekApiKey": "ds-llm-key",
            "asrProvider": "qwen",
            "asrModel": "qwen-audio-3.1-asr-flash-streaming",
            "qwenWorkspaceId": "ws-asr-only",
            "llmProvider": "deepseek",
            "model": "deepseek-flash"
        }),
    );
    assert!(updated["error"].is_null(), "{updated}");
    assert_eq!(
        updated["provider"]["asrEndpoint"],
        "wss://ws-asr-only.cn-beijing.maas.aliyuncs.com/api-ws/v1/inference"
    );
    assert_eq!(
        updated["provider"]["chatEndpoint"],
        "https://api.deepseek.com/chat/completions"
    );

    let ds_custom_asr = send(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "asrProvider": "deepseek",
            "asrEndpoint": "http://127.0.0.1:19000/v1/tools/asr",
            "llmProvider": "deepseek",
            "model": "deepseek-flash"
        }),
    );
    assert!(ds_custom_asr["error"].is_null(), "{ds_custom_asr}");
    let ws_update = send(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "qwenWorkspaceId": "ws-bj-only",
            "model": "deepseek-flash"
        }),
    );
    assert!(ws_update["error"].is_null(), "{ws_update}");
    assert_eq!(ws_update["provider"]["asrProvider"], "deepseek");
    assert_eq!(
        ws_update["provider"]["asrEndpoint"],
        "http://127.0.0.1:19000/v1/tools/asr"
    );
}

#[test]
fn hybrid_qwen_asr_and_deepseek_flash_llm_route_distinct_keys_and_thinking_wire_format() {
    use std::io::{Read, Write};
    use std::time::{Duration, Instant};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let chat_endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let mut observed = Vec::new();
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let header_end = loop {
                let n = stream.read(&mut buf).unwrap();
                assert!(n > 0);
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let head = String::from_utf8_lossy(&raw[..header_end]).into_owned();
            let auth = head
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.eq_ignore_ascii_case("authorization")
                        .then(|| v.trim().to_owned())
                })
                .unwrap_or_default();
            let cl = head
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            while raw.len() < header_end + cl {
                let n = stream.read(&mut buf).unwrap();
                assert!(n > 0);
                raw.extend_from_slice(&buf[..n]);
            }
            let payload: Value =
                serde_json::from_slice(&raw[header_end..header_end + cl]).unwrap();
            observed.push((auth, payload));
            let body = json!({
                "choices": [{
                    "finish_reason": "stop",
                    "message": { "content": "DeepSeek 回答 [S1]" }
                }]
            })
            .to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        }
        observed
    });

    let root = Sandbox::new();
    let mut runtime = KoeRuntime::open(&root.0).unwrap();
    let note = send(
        &mut runtime,
        json!({"type": "create_note", "title": "Hybrid", "text": "下周发布 DeepSeek 4.1 Flash 默认文本模型。"}),
    );
    let record_id = note["selectedRecordId"].as_str().unwrap().to_owned();

    let cfg = send(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "apiKey": "qwen-asr-only-key",
            "deepseekApiKey": "deepseek-llm-only-key",
            "asrProvider": "qwen",
            "llmProvider": "deepseek",
            "model": "deepseek-flash",
            "enableThinking": false,
            "chatEndpoint": chat_endpoint
        }),
    );
    assert!(cfg["error"].is_null(), "{cfg}");
    assert_eq!(cfg["provider"]["llmProvider"], "deepseek");
    assert_eq!(cfg["provider"]["model"], "deepseek-flash");

    let ask1 = send(
        &mut runtime,
        json!({"type": "ask", "question": "下周发布什么", "scope": "record", "recordId": record_id}),
    );
    assert!(ask1["error"].is_null(), "{ask1}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        runtime.poll_timers(50, 200);
        if runtime.snapshot(200)["ask"]["phase"] == "ready" {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(runtime.snapshot(200)["ask"]["phase"], "ready");

    let cfg2 = send(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "llmProvider": "deepseek",
            "model": "deepseek-v4-pro",
            "enableThinking": true,
            "chatEndpoint": chat_endpoint
        }),
    );
    assert!(cfg2["error"].is_null(), "{cfg2}");
    let ask2 = send(
        &mut runtime,
        json!({"type": "ask", "question": "再确认下周发布计划", "scope": "record", "recordId": record_id}),
    );
    assert!(ask2["error"].is_null(), "{ask2}");
    let deadline2 = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline2 {
        runtime.poll_timers(50, 205);
        if runtime.snapshot(205)["ask"]["phase"] == "ready" {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(runtime.snapshot(205)["ask"]["phase"], "ready");

    let observed = server.join().unwrap();
    assert_eq!(observed.len(), 2);
    assert_eq!(observed[0].0, "Bearer deepseek-llm-only-key");
    assert_eq!(observed[0].1["model"], "deepseek-flash");
    assert_eq!(observed[0].1["thinking"]["type"], "disabled");
    assert!(observed[0].1.get("enable_thinking").is_none());

    assert_eq!(observed[1].0, "Bearer deepseek-llm-only-key");
    assert_eq!(observed[1].1["model"], "deepseek-v4-pro");
    assert_eq!(observed[1].1["thinking"]["type"], "enabled");
    assert!(observed[1].1.get("enable_thinking").is_none());
}

#[test]
fn legacy_workspace_without_minutes_vocabulary_opens_and_persisted_vocabulary_survives_reopen() {
    use koe_runtime::McpToolCallState;

    let root = Sandbox::new();
    let mut runtime = KoeRuntime::open(&root.0).unwrap();
    let seed = send(
        &mut runtime,
        json!({"type": "configure_provider", "model": "legacy-seed-model"}),
    );
    assert!(seed["error"].is_null(), "{seed}");
    drop(runtime);

    let legacy_raw: Value = {
        let store = koe_client_services::product_store::ProductStore::open(&root.0).unwrap();
        serde_json::from_str(&store.export_json().unwrap()).unwrap()
    };
    assert!(
        legacy_raw["provider"].get("minutes_vocabulary").is_none(),
        "empty vocabulary must omit minutes_vocabulary in workspace JSON"
    );

    let mut reopened = KoeRuntime::open(&root.0).unwrap();
    let initial = match reopened
        .call_mcp_tool_step("manage_vocabulary", &json!({"action": "get"}), 101)
        .expect("manage_vocabulary get must succeed on legacy workspace")
    {
        McpToolCallState::Completed(Ok(value)) => value,
        other => panic!("unexpected manage_vocabulary get result: {other:?}"),
    };
    assert_eq!(initial["ok"], true);
    assert_eq!(initial["action"], "get");
    assert_eq!(initial["terms"], json!([]));
    assert_eq!(initial["count"], 0);
    assert_eq!(initial["maxTerms"], 200);

    let configured = send(
        &mut reopened,
        json!({
            "type": "configure_provider",
            "model": "deepseek-flash",
            "minutesVocabulary": ["  Kido Kantai  ", "", "   ", "Kotone", "Kido Kantai", "Responsay"]
        }),
    );
    assert!(configured["error"].is_null(), "{configured}");

    let updated_model_only = send(
        &mut reopened,
        json!({"type": "configure_provider", "model": "deepseek-v4-pro"}),
    );
    assert!(updated_model_only["error"].is_null(), "{updated_model_only}");
    drop(reopened);

    let persisted_raw: Value = {
        let store = koe_client_services::product_store::ProductStore::open(&root.0).unwrap();
        serde_json::from_str(&store.export_json().unwrap()).unwrap()
    };
    assert_eq!(
        persisted_raw["provider"]["minutes_vocabulary"],
        json!(["Kido Kantai", "Kotone", "Responsay"])
    );

    let mut reopened_again = KoeRuntime::open(&root.0).unwrap();
    let after_reopen = match reopened_again
        .call_mcp_tool_step("manage_vocabulary", &json!({"action": "get"}), 102)
        .expect("manage_vocabulary get must succeed after reopen")
    {
        McpToolCallState::Completed(Ok(value)) => value,
        other => panic!("unexpected manage_vocabulary get result: {other:?}"),
    };
    assert_eq!(
        after_reopen["terms"],
        json!(["Kido Kantai", "Kotone", "Responsay"])
    );
    assert_eq!(after_reopen["count"], 3);

    let cleared = match reopened_again
        .call_mcp_tool_step(
            "manage_vocabulary",
            &json!({"action": "set", "terms": []}),
            103,
        )
        .expect("clearing vocabulary must succeed")
    {
        McpToolCallState::Completed(Ok(value)) => value,
        other => panic!("unexpected clear result: {other:?}"),
    };
    assert_eq!(cleared["terms"], json!([]));
    assert_eq!(cleared["count"], 0);
    drop(reopened_again);

    let cleared_raw: Value = {
        let store = koe_client_services::product_store::ProductStore::open(&root.0).unwrap();
        serde_json::from_str(&store.export_json().unwrap()).unwrap()
    };
    assert!(
        cleared_raw["provider"].get("minutes_vocabulary").is_none(),
        "cleared vocabulary should be omitted by skip_serializing_if"
    );
}

#[test]
fn open_rejects_manually_edited_unnormalized_or_invalid_minutes_vocabulary() {
    let root = Sandbox::new();
    let mut runtime = KoeRuntime::open(&root.0).unwrap();
    let configured = send(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "model": "deepseek-flash",
            "minutesVocabulary": ["Kido Kantai"]
        }),
    );
    assert!(configured["error"].is_null(), "{configured}");
    drop(runtime);

    let base_raw: Value = {
        let store = koe_client_services::product_store::ProductStore::open(&root.0).unwrap();
        serde_json::from_str(&store.export_json().unwrap()).unwrap()
    };
    let ws_path = root.0.join("product-workspace.json");

    for invalid_terms in [
        json!(["  LeadingWhitespace  "]),
        json!(["DuplicateTerm", "DuplicateTerm"]),
        json!(["Koe\u{2028}injected"]),
        json!(["Koe\u{2029}injected"]),
    ] {
        let mut tampered = base_raw.clone();
        tampered["provider"]["minutes_vocabulary"] = invalid_terms.clone();
        for name in [
            "workspace.db",
            "workspace.db-wal",
            "workspace.db-shm",
            "product-workspace.json.bak",
        ] {
            let _ = fs::remove_file(root.0.join(name));
        }
        fs::write(&ws_path, serde_json::to_string(&tampered).unwrap()).unwrap();

        let err = match KoeRuntime::open(&root.0) {
            Ok(_) => panic!(
                "KoeRuntime::open must reject tampered minutes_vocabulary: {invalid_terms}"
            ),
            Err(err) => err,
        };
        assert!(
            !err.trim().is_empty(),
            "expected non-empty error for tampered minutes_vocabulary {invalid_terms}"
        );
    }
}

#[test]
fn summary_and_live_summary_requests_include_persisted_minutes_vocabulary() {
    use std::io::{Read, Write};
    use std::time::{Duration, Instant};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let chat_endpoint = format!("http://{}/v1/chat/completions", listener.local_addr().unwrap());

    let server = std::thread::spawn(move || {
        let mut prompts = Vec::new();
        for summary_title in ["同步方案", "实时讨论"] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let body_json: Value = loop {
                let n = stream.read(&mut buf).unwrap();
                assert!(n > 0);
                raw.extend_from_slice(&buf[..n]);
                if let Some(end) = raw.windows(4).position(|s| s == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&raw[..end]);
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap();
                    if raw.len() >= end + 4 + content_length {
                        break serde_json::from_slice(&raw[end + 4..end + 4 + content_length])
                            .unwrap();
                    }
                }
            };
            prompts.push(
                body_json["messages"][0]["content"]
                    .as_str()
                    .unwrap()
                    .to_string(),
            );
            let minutes = json!({
                "schemaVersion": 2,
                "title": summary_title,
                "overview": "讨论了同步方案。",
                "topics": [{"text": "同步", "summary": "讨论了同步方案。", "sources": ["S1"]}],
                "decisions": [],
                "actions": [],
                "questions": [],
                "terms": [],
                "reviewItems": []
            })
            .to_string();
            let resp_body = json!({"choices": [{"message": {"content": minutes}}]}).to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            )
            .unwrap();
        }
        prompts
    });

    let root = Sandbox::new();
    let mut runtime = KoeRuntime::open(&root.0).unwrap();
    let cfg = send(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "model": "fixture-model",
            "chatEndpoint": chat_endpoint,
            "minutesVocabulary": ["Kido Kantai", "Kotone", "Responsay"]
        }),
    );
    assert!(cfg["error"].is_null(), "{cfg}");

    let note = send(
        &mut runtime,
        json!({
            "type": "create_note",
            "title": "词汇同步",
            "text": "讨论了同步方案。"
        }),
    );
    let record_id = note["selectedRecordId"].as_str().unwrap().to_owned();
    let sum = send(&mut runtime, json!({"type": "summarize", "recordId": record_id}));
    assert!(sum["error"].is_null(), "{sum}");

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        runtime.poll_timers(50, 200);
        if matches!(
            runtime.record(&record_id).unwrap().analysis,
            koe_engine::product::AnalysisState::Ready { .. }
        ) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(matches!(
        runtime.record(&record_id).unwrap().analysis,
        koe_engine::product::AnalysisState::Ready { .. }
    ));

    let speech = send(
        &mut runtime,
        json!({"type": "configure_speech", "engine": "apple_speech"}),
    );
    assert!(speech["error"].is_null(), "{speech}");
    let ready = send(
        &mut runtime,
        json!({"type": "local_asr_readiness", "state": "ready", "message": "ready"}),
    );
    assert!(ready["error"].is_null(), "{ready}");
    let started = send(
        &mut runtime,
        json!({"type": "start_capture_mode", "mode": "meeting"}),
    );
    assert!(started["error"].is_null(), "{started}");
    let mic = started["microphone"].clone();
    let live_record_id = mic["recordId"].as_str().unwrap().to_owned();
    let mic_started = send(
        &mut runtime,
        json!({
            "type": "microphone_started",
            "recordId": live_record_id,
            "sessionId": mic["sessionId"],
            "lane": "microphone",
            "sampleRate": 16000
        }),
    );
    assert!(mic_started["error"].is_null(), "{mic_started}");
    runtime.ingest_microphone_pcm(koe_runtime::MicrophonePcmChunk {
        record_id: &live_record_id,
        session_id: mic["sessionId"].as_str().unwrap(),
        lane: "microphone",
        sequence: 0,
        samples: &vec![100i16; 3200],
        timing: None,
        last_projected_now_sec: 0,
        now: 210,
    });
    let operation = runtime
        .drain_local_asr_effects()
        .into_iter()
        .find_map(|effect| match effect {
            koe_runtime::LocalAsrEffect::Start { operation_id, .. } => Some(operation_id),
            _ => None,
        })
        .unwrap();
    let final_seg = send(
        &mut runtime,
        json!({
            "type": "local_asr_result",
            "operationId": operation,
            "text": "讨论了同步方案。",
            "startMs": 0,
            "endMs": 1000,
            "isFinal": true
        }),
    );
    assert!(final_seg["error"].is_null(), "{final_seg}");
    let live_sum = send(
        &mut runtime,
        json!({"type": "summarize", "recordId": live_record_id}),
    );
    assert!(live_sum["error"].is_null(), "{live_sum}");

    let live_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < live_deadline {
        runtime.poll_timers(50, 220);
        if matches!(
            runtime.record(&live_record_id).unwrap().live_summary,
            koe_engine::product::AnalysisState::Ready { .. }
        ) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(matches!(
        runtime.record(&live_record_id).unwrap().live_summary,
        koe_engine::product::AnalysisState::Ready { .. }
    ));

    let prompts = server.join().unwrap();
    assert_eq!(prompts.len(), 2);
    for (idx, prompt) in prompts.iter().enumerate() {
        for term in ["Kido Kantai", "Kotone", "Responsay"] {
            assert!(
                prompt.contains(term),
                "outgoing summary prompt #{idx} missing vocabulary term {term}: {prompt}"
            );
        }
    }
}

#[test]
fn doubao_three_slots_survive_replacement_restart_and_independent_clear() {
    let root = Sandbox::new();
    let adapter = Adapter::default();
    adapter.0.lock().unwrap().legacy = Some(json!({"doubao":"ignored"}).to_string());
    let mut runtime = open(&root, &adapter);
    assert!(adapter.0.lock().unwrap().items.is_empty());
    for suffix in ["one", "two"] {
        let response = send(
            &mut runtime,
            json!({"type":"configure_provider","model":"deepseek-flash","asrProvider":"doubao","apiKey":format!("q-{suffix}"),"deepseekApiKey":format!("ds-{suffix}"),"doubaoApiKey":format!("db-{suffix}")}),
        );
        assert!(response["error"].is_null(), "{:?}", response["error"]);
        let vault = adapter.0.lock().unwrap();
        assert_eq!(vault.items.len(), 3);
        assert!(vault.items.values().all(|v| v.ends_with(suffix)));
    }
    drop(runtime);
    let mut runtime = open(&root, &adapter);
    let p = &runtime.snapshot(100)["provider"];
    assert_eq!(p["doubaoCredentialState"], "ready");
    assert!(!p.to_string().contains("db-two"));
    let retried = send(&mut runtime, json!({"type":"retry_provider_credentials","authorize":true}));
    assert!(retried["error"].is_null());
    {
        let vault = adapter.0.lock().unwrap();
        let expected: Vec<_> = vault.items.keys().cloned().map(Some).collect();
        assert_eq!(vault.authorized, expected);
    }
    assert_eq!(p["asrModel"], "volc.seedasr.sauc.duration");
    assert_eq!(p["catalog"]["doubaoAsrModels"].as_array().unwrap().len(), 2);
    let result = send(
        &mut runtime,
        json!({"type":"configure_provider","model":"deepseek-flash","clearDoubaoApiKey":true}),
    );
    assert_eq!(result["provider"]["doubaoCredentialState"], "cleared");
    assert_eq!(adapter.0.lock().unwrap().items.len(), 2);
    assert_eq!(result["provider"]["deepseekConfigured"], true);
    assert_eq!(result["provider"]["qwenConfigured"], true);
    drop(runtime);
    let runtime = open(&root, &adapter);
    assert_eq!(runtime.snapshot(100)["provider"]["doubaoCredentialState"], "cleared");
}

#[test]
fn doubao_switch_resets_override_and_rejects_cross_provider_routes() {
    let root = Sandbox::new();
    let mut runtime = open(&root, &Adapter::default());
    let mut configure = |provider: &str, endpoint: Option<&str>| {
        send(
            &mut runtime,
            json!({"type":"configure_provider","model":"deepseek-flash","asrProvider":provider,"asrEndpoint":endpoint}),
        )
    };
    assert!(configure("qwen", Some("wss://custom.example/asr"))["error"].is_null());
    let url = "wss://openspeech.bytedance.com/api/v3/sauc/bigmodel_nostream";
    assert_eq!(configure("doubao", None)["provider"]["asrEndpoint"], url);
    for bad in [
        "wss://openspeech.bytedance.com.evil.org/asr",
        "wss://openspeech.bytedance.com:8443/asr",
        "https://dashscope.aliyuncs.com/asr",
        "https://api.deepseek.com/asr",
        "https://openspeech.bytedance.com.evil.org/asr",
        "https://openspeech.bytedance.com:8443/asr",
    ] {
        assert!(!configure("doubao", Some(bad))["error"].is_null());
    }
    assert!(!configure("qwen", Some(url))["error"].is_null());
    assert!(configure("qwen", None)["provider"]["asrEndpoint"]
        .as_str()
        .unwrap()
        .starts_with("wss://"));
}

#[test]
fn credentials_real_code_trace_replay() {
    use std::collections::BTreeSet;

    use koe_client_services::product_store::{ProductStore, StoreError, WORKSPACE_DB_FILE};
    use koe_engine::product::CredentialBinding;

    #[derive(Default)]
    struct SharedKeystore {
        items: BTreeMap<String, String>,
        next: u64,
        legacy_json: Option<String>,
        fail_delete: BTreeSet<String>,
        fail_authorize: BTreeSet<String>,
        fail_create_after_insert: bool,
        workspace_path: Option<PathBuf>,
        pending_observed_before_create: Vec<String>,
    }

    struct MockKeystore(Arc<Mutex<SharedKeystore>>);

    impl CredentialStore for MockKeystore {
        fn isolated(&self) -> bool {
            false
        }

        fn read(&mut self, reference: &str) -> Result<Option<String>, CredentialError> {
            Ok(self.0.lock().unwrap().items.get(reference).cloned())
        }

        fn prepare(&mut self, _secret: &str) -> Result<String, CredentialError> {
            let mut g = self.0.lock().unwrap();
            g.next += 1;
            Ok(format!("kc-ref-{}", g.next))
        }

        fn create(&mut self, reference: &str, secret: &str) -> Result<(), CredentialError> {
            let mut g = self.0.lock().unwrap();
            if let Some(path) = &g.workspace_path {
                let needle = format!("\"pending_credentials\":[\"{reference}\"]");
                let found_in = |p: &std::path::Path| {
                    fs::read(p)
                        .map(|bytes| {
                            bytes
                                .windows(needle.len())
                                .any(|window| window == needle.as_bytes())
                        })
                        .unwrap_or(false)
                };
                let wal = path.with_file_name(format!("{WORKSPACE_DB_FILE}-wal"));
                if found_in(path) || found_in(&wal) {
                    g.pending_observed_before_create.push(reference.to_owned());
                }
            }
            g.items.insert(reference.to_owned(), secret.to_owned());
            if g.fail_create_after_insert {
                g.fail_create_after_insert = false;
                return Err(CredentialError);
            }
            Ok(())
        }

        fn delete(&mut self, reference: &str) -> Result<(), CredentialError> {
            let mut g = self.0.lock().unwrap();
            if g.fail_delete.contains(reference) {
                return Err(CredentialError);
            }
            g.items.remove(reference);
            Ok(())
        }

        fn read_legacy(&mut self) -> Result<Option<String>, CredentialError> {
            Ok(self.0.lock().unwrap().legacy_json.clone())
        }

        fn authorize(&mut self, reference: Option<&str>) -> Result<(), CredentialError> {
            let g = self.0.lock().unwrap();
            if let Some(r) = reference {
                if g.fail_authorize.contains(r) {
                    return Err(CredentialError);
                }
            }
            Ok(())
        }
    }

    let dir = Sandbox::new();
    let shared = Arc::new(Mutex::new(SharedKeystore {
        legacy_json: Some(json!({"qwen": "legacy-secret-0"}).to_string()),
        workspace_path: Some(dir.0.join(WORKSPACE_DB_FILE)),
        ..SharedKeystore::default()
    }));

    let mut rt =
        KoeRuntime::open_with_credentials(&dir.0, Box::new(MockKeystore(shared.clone()))).unwrap();
    assert_eq!(rt.snapshot(100)["provider"]["credentialState"], "ready");
    assert!(
        shared
            .lock()
            .unwrap()
            .pending_observed_before_create
            .contains(&"kc-ref-1".to_string()),
        "PR #714 invariant: pending reference must commit to disk before create()"
    );

    shared.lock().unwrap().fail_delete.insert("kc-ref-1".into());
    let rot1 = send(
        &mut rt,
        json!({"type":"configure_provider","apiKey":"secret-2","model":"deepseek-chat"}),
    );
    assert!(rot1["error"].is_string());
    assert_eq!(rot1["provider"]["credentialState"], "ready");
    assert_eq!(
        rt.store_state().provider.retired_credentials,
        vec!["kc-ref-1".to_string()]
    );

    shared
        .lock()
        .unwrap()
        .fail_authorize
        .insert("kc-ref-1".into());
    let auth_fail = send(
        &mut rt,
        json!({"type":"retry_provider_credentials","authorize":true}),
    );
    assert!(auth_fail["error"].is_string());
    assert_eq!(
        auth_fail["provider"]["credentialState"], "ready",
        "PR #605 invariant: retired auth failure must not disable active slot"
    );

    shared.lock().unwrap().fail_delete.insert("kc-ref-2".into());
    let _ = send(
        &mut rt,
        json!({"type":"configure_provider","apiKey":"secret-3","model":"deepseek-chat"}),
    );
    assert_eq!(
        rt.store_state().provider.retired_credentials,
        vec!["kc-ref-1".to_string(), "kc-ref-2".to_string()]
    );
    shared.lock().unwrap().fail_delete.remove("kc-ref-1");
    let partial = send(
        &mut rt,
        json!({"type":"retry_provider_credentials","authorize":false}),
    );
    assert!(partial["error"].is_string());
    assert_eq!(
        rt.store_state().provider.retired_credentials,
        vec!["kc-ref-2".to_string()],
        "PR #605 invariant: partial cleanup must commit already-deleted retired ref"
    );
    assert!(!shared.lock().unwrap().items.contains_key("kc-ref-1"));

    shared.lock().unwrap().fail_delete.clear();
    shared.lock().unwrap().fail_create_after_insert = true;
    shared.lock().unwrap().fail_delete.insert("kc-ref-4".into());
    let crash_sim = send(
        &mut rt,
        json!({"type":"configure_provider","apiKey":"secret-4","model":"deepseek-chat"}),
    );
    assert!(crash_sim["error"].is_string());
    assert!(
        rt.store_state()
            .provider
            .pending_credentials
            .contains(&"kc-ref-4".to_string()),
        "failed create with blocked discard keeps ref recorded for reopen reclamation"
    );
    drop(rt);

    shared.lock().unwrap().fail_delete.clear();
    let mut rt =
        KoeRuntime::open_with_credentials(&dir.0, Box::new(MockKeystore(shared.clone()))).unwrap();
    assert!(rt.store_state().provider.pending_credentials.is_empty());
    assert!(rt.store_state().provider.retired_credentials.is_empty());
    assert!(!shared.lock().unwrap().items.contains_key("kc-ref-4"));
    assert!(!shared.lock().unwrap().items.contains_key("kc-ref-2"));
    assert!(shared.lock().unwrap().items.contains_key("kc-ref-3"));

    let cleared = send(&mut rt, json!({"type":"clear_provider_credential"}));
    assert!(cleared["error"].is_null());
    assert_eq!(cleared["provider"]["credentialState"], "cleared");
    assert_eq!(
        rt.store_state().provider.credential,
        CredentialBinding::Cleared
    );
    drop(rt);

    let rt =
        KoeRuntime::open_with_credentials(&dir.0, Box::new(MockKeystore(shared.clone()))).unwrap();
    assert_eq!(
        rt.snapshot(100)["provider"]["credentialState"],
        "cleared",
        "tombstone_non_resurrection: legacy secret must not resurrect cleared slot"
    );
    assert!(shared.lock().unwrap().items.is_empty());
    drop(rt);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let latch_dir = Sandbox::new();
        let mut store = ProductStore::open(&latch_dir.0).unwrap();
        assert!(!store.requires_reopen());
        fs::set_permissions(&latch_dir.0, fs::Permissions::from_mode(0o300)).unwrap();
        let err = store.transact(|w| {
            w.insert_record(
                "rec-1".into(),
                "Latch".into(),
                koe_engine::product::RecordOrigin::Note,
                0,
                100,
                0,
            )
        });
        assert!(matches!(err, Err(StoreError::CommitUncertain(_))), "{err:?}");
        assert!(store.requires_reopen());
        fs::set_permissions(&latch_dir.0, fs::Permissions::from_mode(0o700)).unwrap();
        let second = store.transact(|w| w.rename_record("rec-1", "Blocked"));
        assert!(matches!(second, Err(StoreError::Unavailable)), "{second:?}");
        assert!(store.requires_reopen());
        drop(store);
        let reopened = ProductStore::open(&latch_dir.0).unwrap();
        assert!(!reopened.requires_reopen());
        assert!(reopened.record("rec-1").is_some());
    }
}
