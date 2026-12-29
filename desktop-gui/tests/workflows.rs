//! Supply-chain rules for the CI and release workflows.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

fn workflow(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../.github/workflows")
        .join(name);
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.replace("\r\n", "\n")
}

/// Split a workflow into its header and the body of each job.
fn split_jobs(text: &str) -> (String, BTreeMap<String, String>) {
    let (header, body) = text.split_once("\njobs:\n").expect("jobs key");
    let mut jobs = BTreeMap::new();
    let mut current = String::new();
    for line in body.lines() {
        let is_job_key = line.starts_with("  ") && !line.starts_with("   ") && line.ends_with(':');
        if is_job_key {
            current = line.trim().trim_end_matches(':').to_string();
            jobs.insert(current.clone(), String::new());
        } else if let Some(job) = jobs.get_mut(&current) {
            job.push_str(line);
            job.push('\n');
        }
    }
    (header.to_string(), jobs)
}

#[test]
fn every_action_is_pinned_to_a_commit() {
    for name in ["ci.yml", "release.yml"] {
        let text = workflow(name);
        let uses: Vec<&str> = text.lines().filter(|l| l.contains("uses: ")).collect();
        assert!(!uses.is_empty());
        for line in uses {
            let (_, reference) = line.split_once('@').expect("action reference");
            let (sha, comment) = reference.split_once(" # ").expect("version comment");
            assert!(
                sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
                "{name}: {line}"
            );
            assert!(!comment.trim().is_empty(), "{name}: {line}");
        }
    }
}

#[test]
fn checkouts_do_not_keep_credentials() {
    for name in ["ci.yml", "release.yml"] {
        let text = workflow(name);
        for step in text.split("actions/checkout@").skip(1) {
            let options: String = step.lines().skip(1).take(2).collect();
            assert!(options.contains("persist-credentials: false"), "{name}");
        }
    }
}

#[test]
fn only_publish_can_write() {
    let (header, jobs) = split_jobs(&workflow("release.yml"));
    assert!(header.ends_with("permissions:\n  contents: read\n"));
    assert!(!header.contains("write"));
    for (name, job) in &jobs {
        let writes = job.contains(": write");
        let overrides = job.contains("permissions:");
        assert_eq!(writes, name == "publish", "{name}");
        assert_eq!(overrides, name == "publish", "{name}");
    }
    let (header, jobs) = split_jobs(&workflow("ci.yml"));
    assert!(header.contains("permissions:\n  contents: read\n"));
    assert!(jobs.values().all(|job| !job.contains("permissions:")));
}

/// Return every secret name referenced as `${{ secrets.<NAME> }}` in `text`.
fn referenced_secrets(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some((_, after)) = rest.split_once("${{ secrets.") {
        let name: String = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        assert!(!name.is_empty(), "empty secret reference");
        names.push(name);
        rest = after;
    }
    names
}

#[test]
fn signing_secrets_stay_out_of_build_jobs() {
    let (_, jobs) = split_jobs(&workflow("release.yml"));
    for (name, job) in &jobs {
        let secrets = referenced_secrets(job);
        let holds_signing_secrets = matches!(name.as_str(), "sign-macos" | "publish");
        if holds_signing_secrets {
            assert!(!secrets.is_empty(), "{name}");
            assert!(job.contains("environment: release"), "{name}");
            for forbidden in ["cargo", "rust-toolchain", "npm", "pip ", "brew "] {
                assert!(!job.contains(forbidden), "{name} runs {forbidden}");
            }
        } else if name == "build-macos" {
            assert!(
                secrets.iter().all(|s| s == "INIX_GHCR_READ_TOKEN"),
                "{name} must only reference read-only INIX_GHCR_READ_TOKEN, got {secrets:?}"
            );
        } else {
            assert!(
                secrets.is_empty(),
                "{name} must not reference secrets, got {secrets:?}"
            );
        }
    }
    assert!(jobs["sign-macos"].contains("helper.requirement"));
    let (_, ci_jobs) = split_jobs(&workflow("ci.yml"));
    for (name, job) in &ci_jobs {
        let secrets = referenced_secrets(job);
        if name == "rust-macos-inix" {
            assert!(
                secrets.iter().all(|s| s == "INIX_GHCR_READ_TOKEN"),
                "ci.yml:{name} must only reference read-only INIX_GHCR_READ_TOKEN, got {secrets:?}"
            );
        } else {
            assert!(
                secrets.is_empty(),
                "ci.yml:{name} must not reference secrets, got {secrets:?}"
            );
        }
    }
}

#[test]
fn publish_verifies_with_an_embedded_release_key() {
    let (_, jobs) = split_jobs(&workflow("release.yml"));
    let publish = &jobs["publish"];
    assert!(
        !burnstick::release_signing::RELEASE_PUBLIC_KEYS.is_empty(),
        "RELEASE_PUBLIC_KEYS must contain at least one release key"
    );
    let matches_embedded = burnstick::release_signing::RELEASE_PUBLIC_KEYS
        .iter()
        .any(|key| publish.contains(&format!("-P \"{key}\"")));
    assert!(
        matches_embedded,
        "publish must verify SHA256SUMS.txt against a key in RELEASE_PUBLIC_KEYS"
    );
}

#[test]
fn publish_accepts_only_the_expected_assets() {
    let (_, jobs) = split_jobs(&workflow("release.yml"));
    let publish = &jobs["publish"];
    assert!(!publish.contains("merge-multiple") && !publish.contains("pattern:"));
    assert!(publish.contains("needs: [preflight, build-cli, sign-macos, build-gui, build-image]"));
    assert!(publish.contains("diff -u expected.txt actual.txt"));

    let assets: Vec<&str> = publish
        .lines()
        .filter_map(|l| l.trim().strip_prefix("f "))
        .collect();
    assert_eq!(assets.len(), 10);
    let mut artifacts: Vec<&str> = assets
        .iter()
        .map(|a| a.split_once('/').unwrap().0)
        .collect();
    artifacts.dedup();
    assert_eq!(
        publish.matches("actions/download-artifact@").count(),
        artifacts.len()
    );
    for artifact in artifacts {
        assert!(publish.contains(&format!(
            "name: {artifact}\n          path: incoming/{artifact}\n"
        )));
    }
}

#[test]
fn releases_are_locked_audited_and_attested() {
    for name in ["ci.yml", "release.yml"] {
        let text = workflow(name);
        for line in text.lines() {
            let builds = ["cargo build", "cargo test", "cargo clippy"]
                .iter()
                .any(|c| line.contains(c));
            assert!(!builds || line.contains("--locked"), "{name}: {line}");
        }
        for lock in [
            "Cargo.lock",
            "desktop-gui/Cargo.lock",
            "appliance-tui/Cargo.lock",
        ] {
            assert!(text.contains(&format!("--file {lock}\n")), "{name}: {lock}");
        }
    }
    let (_, jobs) = split_jobs(&workflow("release.yml"));
    for (name, job) in jobs.iter().filter(|(name, _)| name.starts_with("build-")) {
        assert!(job.contains("needs: preflight\n"), "{name}");
    }
    let publish = &jobs["publish"];
    let attest = publish.find("actions/attest-build-provenance@").unwrap();
    assert!(attest < publish.find("gh release create").unwrap());
    assert!(publish.contains("subject-path: release-files/*"));
}

#[test]
fn crate_manifest_versions_stay_in_sync() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let read_ver = |rel: &str| {
        let text = fs::read_to_string(root.join(rel)).expect("manifest");
        let mut in_pkg = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                in_pkg = trimmed == "[package]";
                continue;
            }
            if in_pkg {
                if let Some(rest) = trimmed.strip_prefix("version = \"") {
                    if let Some(ver) = rest.strip_suffix('"') {
                        return ver.to_string();
                    }
                }
            }
        }
        panic!("missing [package] version in {rel}");
    };
    let canonical = read_ver("Cargo.toml");
    assert_eq!(read_ver("desktop-gui/Cargo.toml"), canonical);
    assert_eq!(read_ver("appliance-tui/Cargo.toml"), canonical);
}

#[test]
fn release_builds_embed_git_tag_version() {
    let (header, jobs) = split_jobs(&workflow("release.yml"));
    assert!(
        header.contains("branches:\n      - main"),
        "release.yml must auto-release on main pushes when Cargo.toml version bumps"
    );
    let preflight = &jobs["preflight"];
    assert!(preflight.contains("python3 scripts/sync-version.py --check"));
    assert!(preflight.contains("python3 scripts/sync-version.py --check --tag"));
    for name in ["build-cli", "build-macos", "build-gui"] {
        let job = &jobs[name];
        let build_lines: Vec<&str> = job.lines().filter(|l| l.contains("cargo build")).collect();
        assert!(!build_lines.is_empty(), "{name} must run cargo build");
        for line in build_lines {
            assert!(
                line.contains(r#"BURNSTICK_RELEASE_VERSION="${RELEASE_TAG#v}""#),
                "{name} cargo build must embed release tag version: {line}"
            );
        }
    }
}
