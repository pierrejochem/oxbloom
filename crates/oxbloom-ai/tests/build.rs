//! `build_model`: the adapter of the configured kind, or why there is none.

use oxbloom_ai::{AiSettings, BuildError, build_model};
use oxbloom_config::Config;

#[test]
fn a_kind_is_built_only_with_its_feature() {
    for (kind, on) in [
        ("openai", cfg!(feature = "openai")),
        ("anthropic", cfg!(feature = "anthropic")),
    ] {
        let toml = format!("[ai]\nkind = \"{kind}\"\nmodel = \"m\"\napi-key = \"k\"");
        let config = Config::from_str(&toml).unwrap();
        let settings = AiSettings::from_config(&config)
            .unwrap()
            .providers
            .remove(0);
        match build_model(settings, None) {
            Ok(model) => {
                assert!(on, "{kind}");
                assert_eq!((model.kind(), model.model()), (kind, Some("m")));
            }
            Err(error) => {
                assert!(!on, "{kind}");
                assert_eq!(error, BuildError::FeatureOff);
            }
        }
    }
}
