//! 12.2 step 6: the `cargo binstall` template in `Cargo.toml` expands to the
//! names the release workflow gives the CLI binaries, for every target it
//! builds, and the install scripts name the same files.

use std::path::Path;

fn read(rel: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(rel))
        .unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// A `key = "value"` line's value in the binstall table.
fn binstall(key: &str) -> String {
    let toml = read("Cargo.toml");
    let table = toml
        .split("[package.metadata.binstall]")
        .nth(1)
        .expect("a [package.metadata.binstall] table");
    let line = table
        .lines()
        .find(|l| l.trim_start().starts_with(&format!("{key} =")))
        .unwrap_or_else(|| panic!("no {key} in the binstall table"));
    line.split_once('=')
        .unwrap()
        .1
        .trim()
        .trim_matches('"')
        .to_string()
}

/// The (target, ext) pairs of `build-cli`'s matrix in release.yml.
fn release_targets() -> Vec<(String, String)> {
    let yml = read("../.github/workflows/release.yml");
    let job = yml.split("  build-cli:").nth(1).unwrap();
    let job = job.split("\n  build-wheels:").next().unwrap();
    let mut out = Vec::new();
    let mut target = None;
    for l in job.lines() {
        let l = l.trim();
        if let Some(t) = l.strip_prefix("- target:") {
            target = Some(t.trim().to_string());
        } else if let Some(x) = l.strip_prefix("ext:") {
            if let Some(t) = target.take() {
                out.push((t, x.trim().trim_matches('"').to_string()));
            }
        }
    }
    out
}

#[test]
fn the_binstall_template_names_every_release_binary() {
    let repo = "https://github.com/toarchkumar/mnemo";
    assert!(read("Cargo.toml").contains(&format!("repository = \"{repo}\"")));
    assert_eq!(binstall("pkg-fmt"), "bin");
    let template = binstall("pkg-url");
    let targets = release_targets();
    assert_eq!(targets.len(), 5, "{targets:?}");
    let version = "0.16.0";
    for (target, ext) in &targets {
        let url = template
            .replace("{ repo }", repo)
            .replace("{ version }", version)
            .replace("{ target }", target)
            .replace("{ binary-ext }", ext);
        // The release's own name for it (release.yml's "Stage and rename").
        let name = format!("mnemo-v{version}-{target}{ext}");
        assert_eq!(
            url,
            format!("{repo}/releases/download/v{version}/{name}"),
            "{target}"
        );
        // And the install scripts download the same name.
        if ext.is_empty() {
            assert!(read("../install.sh").contains("name=\"mnemo-v$version-$tgt\""));
            assert!(
                read("../install.sh").contains(&format!("echo \"{target}\"")),
                "{target}"
            );
        } else {
            assert!(read("../install.ps1").contains("$name = \"mnemo-v$version-$target.exe\""));
            assert!(read("../install.ps1").contains(&format!("$target = '{target}'")));
        }
    }
}

/// v0200-d3: the MCP registry's `server.json` names this version's bundle,
/// and the bundle's build script, launcher and manifest cover exactly the
/// binaries the release builds.
#[test]
fn the_mcp_bundle_names_this_version_and_every_release_binary() {
    let v = env!("CARGO_PKG_VERSION");
    let server: serde_json::Value = serde_json::from_str(&read("../server.json")).unwrap();
    assert_eq!(server["name"], "io.github.toarchkumar/mnemo");
    assert_eq!(server["version"], v, "bump server.json with the manifests");
    let bundles: Vec<&serde_json::Value> = server["packages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["registryType"] == "mcpb")
        .collect();
    assert_eq!(bundles.len(), 1);
    assert_eq!(
        bundles[0]["identifier"],
        format!("https://github.com/toarchkumar/mnemo/releases/download/v{v}/mnemo-v{v}.mcpb")
    );
    // The release fills in the hash; a checked-in one would be stale.
    assert!(bundles[0].get("fileSha256").is_none());
    assert!(server["description"].as_str().unwrap().len() <= 100);

    let manifest: serde_json::Value =
        serde_json::from_str(&read("../integrations/mcpb/manifest.json")).unwrap();
    assert!(manifest.get("version").is_none(), "build.sh sets it");
    let win = manifest["server"]["mcp_config"]["platform_overrides"]["win32"]["command"]
        .as_str()
        .unwrap();
    let build = read("../integrations/mcpb/build.sh");
    let launcher = read("../integrations/mcpb/mnemo.sh");
    let targets = release_targets();
    assert_eq!(targets.len(), 5);
    for (target, ext) in &targets {
        assert!(build.contains(target.as_str()), "build.sh misses {target}");
        if ext.is_empty() {
            assert!(
                launcher.contains(&format!("target={target}")),
                "mnemo.sh misses {target}"
            );
        } else {
            assert!(win.ends_with(&format!("mnemo-{target}{ext}")), "{win}");
        }
    }
}

/// v0.27.0 (REV-033.1): the Node.js/TypeScript package (`mnemo-engine`) and
/// its 5 `@emnemo/mnemo-engine-<target>` optionalDependencies stay in lockstep
/// with the workspace version, carry zero mandatory runtime dependencies, and
/// match the 5 native targets built by `release.yml`.
#[test]
fn the_node_package_manifest_matches_this_version_and_all_five_targets() {
    let v = env!("CARGO_PKG_VERSION");

    // Cargo crate version matches workspace version.
    let node_toml = read("bindings/node/Cargo.toml");
    let cargo_ver = node_toml
        .lines()
        .find_map(|l| l.trim().strip_prefix("version = "))
        .expect("version in bindings/node/Cargo.toml")
        .trim_matches('"');
    assert_eq!(cargo_ver, v, "bump bindings/node/Cargo.toml with manifests");

    // package.json version, zero runtime dependencies, exports, and 5 optionalDependencies.
    let pkg: serde_json::Value = serde_json::from_str(&read("bindings/node/package.json")).unwrap();
    assert_eq!(pkg["name"], "mnemo-engine");
    assert_eq!(
        pkg["version"], v,
        "bump bindings/node/package.json with manifests"
    );
    if let Some(deps) = pkg.get("dependencies").and_then(|d| d.as_object()) {
        assert!(
            deps.is_empty(),
            "mnemo-engine must have zero mandatory runtime dependencies: {deps:?}"
        );
    }
    for subpath in [".", "./vercel-ai", "./langgraph", "./agents", "./openclaw"] {
        assert!(
            pkg["exports"].get(subpath).is_some(),
            "bindings/node/package.json missing export {subpath}"
        );
    }
    let oc_ext = pkg["openclaw"]["extensions"]
        .as_array()
        .expect("bindings/node/package.json missing openclaw.extensions");
    assert!(
        oc_ext.iter().any(|e| e.as_str() == Some("./openclaw.mjs")),
        "openclaw.extensions must include ./openclaw.mjs"
    );
    assert!(
        pkg["openclaw"]["compat"]["pluginApi"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "bindings/node/package.json missing openclaw.compat.pluginApi"
    );
    assert!(
        pkg["openclaw"]["build"]["openclawVersion"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "bindings/node/package.json missing openclaw.build.openclawVersion"
    );
    assert!(
        pkg["openclaw"]["install"]["minHostVersion"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "bindings/node/package.json missing openclaw.install.minHostVersion"
    );
    assert_eq!(
        pkg["openclaw"]["icon"].as_str(),
        Some("./assets/icon.png"),
        "bindings/node/package.json missing openclaw.icon"
    );
    let icon_meta = std::fs::metadata(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("bindings/node/assets/icon.png"),
    )
    .expect("bindings/node/assets/icon.png must exist");
    assert!(
        icon_meta.len() > 0 && icon_meta.len() <= 512 * 1024,
        "bindings/node/assets/icon.png must be non-empty and <= 512 KiB"
    );
    let files = pkg["files"]
        .as_array()
        .expect("bindings/node/package.json missing files array");
    for required in [
        "openclaw.plugin.json",
        "openclaw.js",
        "openclaw.mjs",
        "openclaw.d.ts",
        "openclaw.d.mts",
        "assets/icon.png",
    ] {
        assert!(
            files.iter().any(|f| f.as_str() == Some(required)),
            "bindings/node/package.json files missing {required}"
        );
    }

    let targets = [
        "darwin-arm64",
        "darwin-x64",
        "linux-x64-gnu",
        "linux-arm64-gnu",
        "win32-x64-msvc",
    ];
    let opt = pkg["optionalDependencies"]
        .as_object()
        .expect("optionalDependencies object in bindings/node/package.json");
    assert_eq!(opt.len(), targets.len(), "expected exactly 5 npm targets");
    let yml = read("../.github/workflows/release.yml");
    for t in targets {
        let key = format!("@emnemo/mnemo-engine-{t}");
        assert_eq!(
            opt.get(&key).and_then(|x| x.as_str()),
            Some(v),
            "optionalDependencies[{key}] must match {v}"
        );
        assert!(
            yml.contains(&format!("npm_target: {t}")),
            "release.yml build-node/check-npm missing target {t}"
        );
    }

    // `.github/release-npm` must strictly say `true` or `false`.
    let flag = read("../.github/release-npm");
    assert!(
        matches!(flag.trim(), "true" | "false"),
        ".github/release-npm must say true or false, got {flag:?}"
    );
}

/// v0.34.0 (REV-044.3): the reusable PR Decision Brief composite GitHub Action
/// pins its default CLI release tag to this crate's version and verifies
/// downloaded binaries against SHA256SUMS (never unverified `curl | sh`).
#[test]
fn the_pr_brief_action_pins_this_version_and_verifies_sha256sums() {
    let tag = format!("v{}", env!("CARGO_PKG_VERSION"));
    let yml = read("../actions/pr-brief/action.yml");
    assert!(
        yml.contains(&format!("default: \"{tag}\"")),
        "bump actions/pr-brief/action.yml default version to {tag} with manifests"
    );
    assert!(
        !yml.contains("github.event."),
        "actions/pr-brief/action.yml must never interpolate github.event.* in shell blocks"
    );
    let script = read("../actions/pr-brief/pr-brief.mjs");
    assert!(
        script.contains(&format!("'{tag}'")),
        "bump actions/pr-brief/pr-brief.mjs fallback default version to {tag} with manifests"
    );
    assert!(
        script.contains("SHA256SUMS") && script.contains("timingSafeEqual"),
        "actions/pr-brief/pr-brief.mjs must verify downloaded binaries against SHA256SUMS"
    );
}
