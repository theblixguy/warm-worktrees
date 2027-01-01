use super::{
    Pending, build, cache, checkout, lock_checkout, project, publish, put, success, wait_for,
};
use serde_json::{Value, json};
use std::fs;

#[test]
fn retry_restores_only_the_profile_products_from_the_last_successful_build() {
    let repo = project(
        r#"{
            poolSize: 1,
            profiles: [{
                executable: "sh",
                caches: [{directory: "cache", copyToNewCheckouts: ["objects"]}]
            }]
        }"#,
    );
    build(
        &repo,
        &[
            "sh",
            "-ec",
            "mkdir -p cache/objects; echo complete > cache/objects/value; touch cache/local",
        ],
    );
    let original = checkout(&repo);
    let failed = repo
        .cmd()
        .args([
            "run",
            "--",
            "sh",
            "-ec",
            "echo broken > cache/objects/value; touch cache/partial; exit 42",
        ])
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(42));

    put(&cache(&repo), "objects/value", "caller");
    let value = build(
        &repo,
        &[
            "sh",
            "-ec",
            "test ! -e cache/partial; test ! -e cache/local; cat cache/objects/value",
        ],
    );
    assert_eq!(value, "complete\n");
    let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    assert_eq!(report["checkout"], json!(original));
    assert_eq!(report["createdCheckout"], false);
    assert_eq!(report["reuse"]["restoredCaches"], json!(["cache/objects"]));
}

#[test]
fn a_changed_build_environment_skips_profile_cache_restoration() {
    let mut config = json!({
        "poolSize": 1,
        "env": {"MODE": "debug"},
        "profiles": [{
            "executable": "sh",
            "caches": [{"directory": "cache", "copyToNewCheckouts": true}]
        }]
    });
    let repo = project(&config);
    let original = publish(&repo, "debug");

    config["env"]["MODE"] = json!("release");
    fs::write(repo.repo.join("warm.json5"), config.to_string()).unwrap();
    let output = build(
        &repo,
        &[
            "sh",
            "-ec",
            r#"echo "$MODE"; if [ -e cache/result ]; then cat cache/result; fi"#,
        ],
    );
    assert_eq!(checkout(&repo), original);
    assert_eq!(output, "release\n");
}

#[test]
fn profile_caches_can_restore_safe_entries_independently() {
    let repo = project(
        r#"{
            outputs: ["cache/export/package"],
            profiles: [
                {
                    executable: "sh",
                    caches: [{ directory: "cache", copyToNewCheckouts: "entries" }]
                }
            ]
        }"#,
    );
    let cache = cache(&repo);
    put(&cache, "export/local", "caller");
    put(&cache, "info", "local");
    fs::create_dir_all(cache.join("bad/.git")).unwrap();

    assert_eq!(
        build(
            &repo,
            &[
                "sh",
                "-ec",
                "test ! -e cache/bad
test ! -e cache/export/local
cat cache/info
mkdir -p cache/export
echo delivered > cache/export/package
echo built > cache/info
mkdir cache/new
ln -s /tmp cache/outside"
            ]
        ),
        "local"
    );

    lock_checkout(&repo, &checkout(&repo));
    assert_eq!(
        build(
            &repo,
            &[
                "sh",
                "-ec",
                "test ! -e cache/outside
test -d cache/new
cat cache/info
mkdir -p cache/export
echo delivered > cache/export/package"
            ]
        ),
        "built\n"
    );
    assert_eq!(
        fs::read_to_string(cache.join("export/local")).unwrap(),
        "caller"
    );
}

#[test]
fn fresh_checkout_restores_products_but_keeps_build_database_local() {
    let repo = project(
        r#"{
            profiles: [
                {
                    executable: "sh",
                    caches: [
                        {
                            directory: "cache",
                            copyToNewCheckouts: { entriesExcept: ["build/db"] }
                        }
                    ]
                }
            ]
        }"#,
    );
    build(
        &repo,
        &[
            "sh",
            "-ec",
            "mkdir -p cache/build/db cache/build/obj; pwd > cache/build/db/origin; echo object > cache/build/obj/value",
        ],
    );

    let original_checkout = checkout(&repo);
    lock_checkout(&repo, &original_checkout);

    assert_eq!(
        build(
            &repo,
            &[
                "sh",
                "-ec",
                "test ! -e cache/build/db; cat cache/build/obj/value"
            ]
        ),
        "object\n"
    );
    assert_eq!(
        fs::read_to_string(original_checkout.join("cache/build/db/origin"))
            .unwrap()
            .trim(),
        original_checkout.to_str().unwrap()
    );
}

#[test]
fn third_checkout_prefers_complete_profile_cache_to_local_and_in_progress_caches() {
    let repo = project(
        r#"{
            profiles: [
                {
                    executable: "sh",
                    caches: [{ directory: "cache", copyToNewCheckouts: true }]
                }
            ],
            poolSize: 3
        }"#,
    );
    publish(&repo, "completed");
    let done = repo.root.path().join("finish");
    let marker = ["a", "b"].map(|s| repo.root.path().join(s));
    let script = r#"mkdir -p cache
echo unfinished > cache/result
touch "$1"
while [ ! -f "$2" ]; do sleep .05; done"#;
    let mut builds = marker.each_ref().map(|ready| {
        Pending::build(
            &repo,
            script,
            &[ready.to_str().unwrap(), done.to_str().unwrap()],
        )
    });

    wait_for(|| marker.iter().all(|p| p.is_file()));
    put(&cache(&repo), "result", "local");

    let result = repo
        .cmd()
        .args(["run", "--no-wait", "--", "sh", "-ec", "cat cache/result"])
        .output()
        .unwrap();

    fs::write(done, "").unwrap();
    for job in &mut builds {
        job.complete();
    }

    assert_eq!(success(result), "completed");
}
