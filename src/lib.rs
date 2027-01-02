pub mod ab_plots;
pub mod analysis_tools;
pub mod audio_dsp;
pub mod bridge;
pub mod bridge_identity;
pub mod config;
pub mod consolidated;
pub mod file_tools;
pub mod fragment_compare;
pub mod fx_chain_cli;
pub mod guide;
pub mod host;
pub mod install;
pub mod lanes;
pub mod legacy_aliases;
pub mod logging;
pub mod logs;
pub mod mastering_dsp;
pub mod music_theory;
pub mod render_cli;
pub mod server;
pub mod plan_execute;
pub mod render_metrics;
pub mod setup;
pub mod stem_mix;
pub mod surface;
pub mod win32;

pub fn default_missing_item_index() -> i64 {
    -1
}

pub fn any_json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::Schema::from(serde_json::Map::new())
}

#[cfg(test)]
mod schema_tests {
    #[test]
    fn any_json_schema_is_object_not_bool() {
        let s = super::any_json_schema(&mut schemars::SchemaGenerator::default());
        let v = serde_json::to_value(&s).unwrap();
        assert!(v.is_object(), "expected JSON object schema, got {v}");
    }
}
