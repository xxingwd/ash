//! Schema 25 migration profiles are historical snapshots, not runtime defaults.
use ash_agent::Profile;

#[test]
fn schema25_bot_profiles_still_round_trip() {
    let frozen: serde_json::Value = serde_json::from_str(include_str!(
        "../../../scripts/fixtures/bot-profiles-schema25.json"
    ))
    .unwrap();
    assert_eq!(
        ash_agent::BASE_INSTRUCTIONS,
        frozen["base_system_prompt"].as_str().unwrap()
    );
    for name in ["legacy", "generic"] {
        let profile: Profile = serde_json::from_value(frozen[name].clone()).unwrap();
        assert_eq!(serde_json::to_value(profile).unwrap(), frozen[name]);
    }
}
