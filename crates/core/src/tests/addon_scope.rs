//! Earlier versions of the app ran a metadata add-on inside themselves, on a port of the device.
//! Its registrations stay in old stores and only say where history came from: the port may be
//! another app's by now, so they must never become network targets.
use super::{put_addon, Data};
use crate::Core;
use veylo_base::json;
use veylo_base::json::Value;

/// The embedded metadata addon with a search catalog and stream resource.
fn embedded() -> Value {
    json!({"id":"com.aio.metadata.rs","name":"Embedded metadata","version":"1",
        "types":["movie"],"resources":["catalog","stream"],
        "catalogs":[{"type":"movie","id":"search","name":"Search",
            "extra":[{"name":"search","isRequired":true}]}]})
}

async fn asked(core: &Core, request: Value, field: &str) -> Vec<String> {
    core.execute(request).await.unwrap()[field]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["addon_url"].as_str().map(str::to_owned))
        .collect()
}

#[veylo_base::async_test]
async fn a_registration_of_the_embedded_addon_is_never_asked() {
    const OLD: &str = "http://127.0.0.1:7099/manifest.json?v=6";
    const OWN: &str = "http://127.0.0.1:7201/manifest.json";
    let data = Data::new();
    let core = data.core();
    put_addon(&core, OLD, &embedded());
    // An add-on somebody runs on this device is another matter.
    let mut own = embedded();
    own["id"] = json!("mine");
    put_addon(&core, OWN, &own);
    let streams = json!({"op":"streams_targets","type":"movie","id":"tt0133093"});
    assert_eq!(asked(&core, streams.clone(), "targets").await, [OWN]);
    let mut old = streams;
    old["addon_url"] = json!(OLD);
    let error = core.execute(old).await.unwrap_err();
    assert!(error.to_string().contains("not running"), "{error}");
    // It stays among the installed ones, where the app can take it out.
    let installed = core.execute(json!({"op":"addons"})).await.unwrap();
    assert!(installed["addons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["manifest_url"] == OLD));
}
