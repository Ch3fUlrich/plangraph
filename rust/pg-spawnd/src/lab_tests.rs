use super::*;
use serde_json::json;
use std::path::PathBuf;

#[test]
fn private_lab_route_refuses_every_training_leg_even_as_a_fallback() {
    let profile = Lab {
        enabled: true,
        ..Lab::default()
    };
    let clean = json!({"id": "safe", "trains_on_data": false});
    let training = json!({"id": "training", "trains_on_data": true});
    let mut plan = json!({"first_leg": clean, "legs": [clean, training],
        "review_seats": [clean, training]});
    assert!(guard_route(&profile, None, &mut plan).is_ok());
    assert_eq!(plan["legs"], json!([clean]));
    assert_eq!(plan["review_seats"], json!([clean]));
    plan["first_leg"] = training;
    assert!(guard_route(&profile, None, &mut plan).is_err());
}

#[test]
fn lab_prompt_rejects_a_listed_data_path_before_assembly() {
    let profile = Lab {
        enabled: true,
        deny_paths: vec![PathBuf::from("data")],
        ..Lab::default()
    };
    let card = json!({"diff_ref": {"paths": ["data/sample.csv"]}});
    assert!(guard_prompt_with(&profile, &card, &BTreeMap::new()).is_err());
}
