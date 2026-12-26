//! Answers about the configuration, the same with the app and without it.

use opencomm_core::{
    api::{ConfigReply, Response, UpdateConfig, UpdateReply},
    config::{self, ConfigChange, ConfigStore},
};
use serde_json::json;

pub fn config(store: &ConfigStore) -> Response {
    let config = store.active();
    Response::Config(ConfigReply {
        config: config.to_value(),
        revision: config.revision(),
        path: store.paths().config_file(),
        mcp_token_file: store.paths().mcp_token_file(),
        warnings: config::warnings(config),
        issues: store.issues().to_vec(),
        unused: store.unused().to_vec(),
        only_defaults: store.only_defaults(),
    })
}

pub fn update(change: &ConfigChange) -> UpdateReply {
    UpdateReply {
        applied: change.applied,
        changed: change.changed.clone(),
        effects: change.effects.clone(),
        warnings: change.warnings.clone(),
        revision: change.revision,
        config: change.new.to_value(),
        backup: change.backup.clone(),
    }
}

pub fn mute_patch(muted: bool) -> UpdateConfig {
    let mut update = UpdateConfig::default();
    update
        .patch
        .insert("alerts".into(), json!({ "muted": muted }));
    update
}
