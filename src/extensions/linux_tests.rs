use super::*;
use std::fs;
use std::os::unix::fs::symlink;

struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("test-bowser-{}", crate::session::new_slot_id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn file(&self, name: &str, text: &str) {
        fs::write(self.0.join(name), text).unwrap();
    }
    fn sample(&self) -> Package {
        self.file("manifest.json",r#"{
            "manifest_version":3,"name":"Example","version":"1.2","permissions":["storage"],
            "action":{"default_popup":"hello.html"},"options_ui":{"page":"opt.html"},
            "content_scripts":[{"matches":["*://*.example.org/*"],"exclude_matches":["https://example.org/private/*"],
            "js":["article.js"],"css":["article.css"],"run_at":"document_start","all_frames":true}]}"#);
        self.file("article.js", "document.title='Example';");
        self.file("article.css", "p{color:blue}");
        self.file("hello.html", "<title>Hello</title>");
        self.file("opt.html", "<title>Options</title>");
        Package::prepare(&self.0, &self.0, false).unwrap()
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn load_and_manage_the_reviewed_copy_only() {
    let source = Sandbox::new();
    let profile = Sandbox::new();
    let package = source.sample();
    let id = package.id.clone();
    assert!(is_valid_id(&id));
    assert!(package.storage);
    let script = &package.scripts[0];
    assert!(script.frames);
    assert_eq!(script.when, Timing::Start);
    assert_eq!(
        script.allow,
        [
            "http://*.example.org/*",
            "http://example.org/*",
            "https://*.example.org/*",
            "https://example.org/*"
        ]
    );
    assert_eq!(script.block, ["https://example.org/private/*"]);
    assert_eq!(package.popup.as_deref(), Some("hello.html"));
    assert_eq!(package.options.as_deref(), Some("opt.html"));
    source.file("article.js", "changed after review");
    let mut catalog = Catalog::open(&profile.0, false);
    catalog.install(package).unwrap();
    assert!(catalog.install(source.sample()).is_err());
    let mut catalog = Catalog::open(&profile.0, false);
    assert_eq!(
        catalog.active().next().unwrap().code("article.js"),
        "document.title='Example';"
    );
    assert!(catalog.set("../../extensions", Some(true)).is_err());
    assert!(
        catalog
            .storage_request(&id, r#"{"op":"set","arg":{"count":4}}"#)
            .is_ok()
    );
    assert_eq!(
        catalog
            .storage_request(&id, r#"{"op":"get","arg":{"count":0,"theme":"blue"}}"#)
            .unwrap(),
        value!({"theme":"blue","count":4})
    );
    catalog.set(&id, Some(false)).unwrap();
    assert_eq!(catalog.active().count(), 0);
    assert!(catalog.storage_request(&id, r#"{"op":"get"}"#).is_err());
    assert!(!catalog.entries()[0].enabled);
    let mut catalog = Catalog::open(&profile.0, false);
    assert_eq!(catalog.active().count(), 0);
    catalog.set(&id, Some(true)).unwrap();
    assert_eq!(
        catalog
            .storage_request(&id, r#"{"op":"get","arg":["count"]}"#)
            .unwrap(),
        value!({"count":4})
    );
    assert_eq!(Catalog::open(&profile.0, true).active().count(), 0);
    catalog.set(&id, None).unwrap();
    assert!(!catalog.storage_file(&id).exists());
    assert!(Catalog::open(&profile.0, false).entries().is_empty());
}

#[test]
fn refuses_privileged_or_ambiguous_access_and_external_files() {
    let root = Sandbox::new();
    root.file("script.js", "void 0");
    for field in [
        r#""permissions":["tabs"]"#,
        r#""host_permissions":["<all_urls>"]"#,
        r#""background":{"service_worker":"missing.js"}"#,
        r#""background":{"service_worker":"../script.js"}"#,
        r#""background":{"service_worker":"script.js","type":"eval"}"#,
        r#""background":{"service_worker":"script.js","page":"script.js"}"#,
        r#""optional_permissions":["cookies"]"#,
        r#""permissions":["storage"],"permissions":[]"#,
    ] {
        root.file("manifest.json",&format!(r#"{{"manifest_version":3,"name":"Test","version":"1",{field},"content_scripts":[{{"matches":["https://*/*"],"js":["script.js"]}}]}}"#));
        assert!(
            Package::prepare(&root.0, &root.0, false).is_err(),
            "{field}"
        );
    }
    for field in [
        r#""matches":[]"#,
        r#""matches":["file:///*"]"#,
        r#""matches":["https://example.org:80/*"]"#,
        r#""matches":["https://*/*"],"world":"MAIN""#,
        r#""matches":["<all_urls>"],"include_globs":["allowed"]"#,
        r#""matches":["<all_urls>"],"match_about_blank":true"#,
        r#""matches":["<all_urls>"],"unknown":42"#,
    ] {
        root.file("manifest.json",&format!(r#"{{"manifest_version":3,"name":"Test","version":"1","content_scripts":[{{{field},"js":["script.js"]}}]}}"#));
        assert!(
            Package::prepare(&root.0, &root.0, false).is_err(),
            "{field}"
        );
    }
    let _ = root.sample();
    symlink(root.0.join("article.js"), root.0.join("link")).unwrap();
    assert!(matches!(
        inspect_source(&root.0),
        Err(ExtensionError::LinkNotAllowed)
    ));
    assert_eq!(
        patterns(&["<all_urls>".into()]).unwrap(),
        ["http://*/*", "https://*/*"]
    );
}

#[test]
fn does_not_overwrite_damaged_storage_or_load_modified_code() {
    let source = Sandbox::new();
    let profile = Sandbox::new();
    let mut catalog = Catalog::open(&profile.0, false);
    catalog.install(source.sample()).unwrap();
    let mut file: Value = serde_json::from_slice(&fs::read(&catalog.file).unwrap()).unwrap();
    file["installed"][0]["files"]["article.js"] = Value::String(base64_encode(b"modified"));
    let changed = serde_json::to_vec(&file).unwrap();
    fs::write(&catalog.file, &changed).unwrap();
    let mut after = Catalog::open(&profile.0, false);
    assert!(after.error.is_some());
    assert!(after.install(source.sample()).is_err());
    assert_eq!(fs::read(&catalog.file).unwrap(), changed);
}

#[test]
fn background_code_must_belong_to_the_reviewed_copy() {
    let root = Sandbox::new();
    root.file("start.js", "const answer = 42;");
    root.file("ready.js", "void answer;");
    root.file("page.html", "<script src='ready.js'></script>");
    for (version, background, valid) in [
        (
            2,
            r#"{"scripts":["start.js","ready.js"],"persistent":false}"#,
            true,
        ),
        (2, r#"{"page":"page.html"}"#, true),
        (2, r#"{"scripts":["start.js"],"page":"page.html"}"#, false),
        (2, r#"{"page":"https://example.org/page.html"}"#, false),
        (3, r#"{"service_worker":"start.js","type":"module"}"#, true),
        (3, r#"{"service_worker":"page.html"}"#, false),
        (3, r#"{"scripts":["start.js"]}"#, false),
    ] {
        root.file("manifest.json",&format!(r#"{{"manifest_version":{version},"name":"Local","version":"1","background":{background},"action":{{}}}}"#));
        let prepared = Package::prepare(&root.0, &root.0, false);
        assert_eq!(prepared.is_ok(), valid, "{background}");
        if let Ok(package) = prepared {
            assert!(package.background.is_some());
            assert!(package.has_button());
        }
    }
}

#[test]
fn signed_package_is_staged_privately_and_always_cleaned_up() {
    use std::io::{Cursor, Write};
    let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
    z.start_file("manifest.json", zip::write::SimpleFileOptions::default())
        .unwrap();
    z.write_all(br#"{"manifest_version":3,"version":"1.0","name":"Signed example","content_scripts":[{"matches":["https://example.org/*"],"js":["script.js"]}]}"#).unwrap();
    z.start_file("script.js", zip::write::SimpleFileOptions::default())
        .unwrap();
    z.write_all(b"document.title='Hello'").unwrap();
    let zip = z.finish().unwrap().into_inner();
    let (mut bytes, id, _) = crate::crx::tests::signed_crx_for_tests(&zip);
    let stage = Sandbox::new();
    let (inspection, files) = source::unpack(&stage.0, &bytes, None).unwrap();
    let package = Package::validate(inspection.manifest, files).unwrap();
    assert_eq!(package.manifest.name, "Signed example");
    let store = Package::from_store(&stage.0, &id, &bytes).unwrap();
    assert_eq!(store.id, package.id);
    assert!(Package::from_store(&stage.0, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", &bytes).is_err());
    *bytes.last_mut().unwrap() ^= 1;
    assert!(source::unpack(&stage.0, &bytes, None).is_err());
    assert_eq!(fs::read_dir(&stage.0).unwrap().count(), 0);
}

#[test]
fn resolves_localized_extension_name_from_reviewed_files_and_rejects_spoofed_names() {
    let source = Sandbox::new();
    let profile = Sandbox::new();
    let make = |locale: &str, name: &str| {
        source.file("manifest.json",&format!(r#"{{"name":"__MSG_title__","default_locale":"{locale}","manifest_version":3,"version":"1","content_scripts":[{{"matches":["https://example.org/*"],"js":["x.js"]}}]}}"#));
        source.file("x.js", "void 0;");
        std::fs::create_dir_all(source.0.join("_locales/en")).unwrap();
        source.file(
            "_locales/en/messages.json",
            &value!({"Title":{"message":name}}).to_string(),
        );
        Package::prepare(&profile.0, &source.0, false)
    };
    assert!(make("../en", "Test").is_err());
    assert!(make("en", "First\u{202e}Second").is_err());
    let package = make("en", "Nice name").unwrap();
    let mut catalog = Catalog::open(&profile.0, false);
    assert_eq!(package.manifest.name, "Nice name");
    catalog.install(package).unwrap();
    let catalog = Catalog::open(&profile.0, false);
    assert_eq!(catalog.entries()[0].name, "Nice name");
}

#[test]
fn host_grants_are_explicit_and_independent_of_tabs_and_content_scripts() {
    let root = Sandbox::new();
    root.file("worker.js", "void 0;");
    root.file("inject.js", "document.title = 'hello';");
    let load = |permission: &str| {
        root.file(
            "manifest.json",
            &value!({
                "name":"Test", "version":"1", "manifest_version":3,
                "permissions":["tabs","scripting"],
                "host_permissions":[permission],
                "background":{"service_worker":"worker.js"},
                "content_scripts":[{"matches":["https://*/*"],"js":["worker.js"]}]
            })
            .to_string(),
        );
        Package::prepare(&root.0, &root.0, false)
    };
    for pattern in [
        "file:///*",
        "https://user@example.org/*",
        "https://example.org/site/*",
        "http://example.org:80/*",
        "https://example.org/*?",
    ] {
        assert!(load(pattern).is_err(), "{pattern}");
    }
    let p = load("https://*.example.org/*").unwrap();
    assert!(p.permits("tabs"));
    for host in [
        "https://example.org",
        "https://sub.EXAMPLE.org",
        "https://a.b.c.example.org:9001/",
    ] {
        assert!(p.grants_host(&url::Url::parse(host).unwrap()));
    }
    for host in [
        "http://example.org",
        "https://example.org.evil.test",
        "https://notexample.org",
        "https://example.org@evil.test",
        "bowser://settings",
    ] {
        assert!(!p.grants_host(&url::Url::parse(host).unwrap()), "{host}");
    }
    assert!(
        p.injection(&[value!("inject.js")])
            .unwrap()
            .contains("hello")
    );
    for blocked in [
        "../inject.js",
        "manifest.json",
        "missing.js",
        "/inject.js",
        "https://example.org/a.js",
    ] {
        assert!(p.injection(&[value!(blocked)]).is_err());
    }
    assert!(root.sample().injection(&[value!("article.js")]).is_err());
}

#[test]
fn shield_network_rules_compile_and_profile_updates_are_atomic() {
    let profile = Sandbox::new();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("extensions/bowser-shield");
    let package = Package::prepare(&profile.0, &source, false).unwrap();
    assert_eq!(package.manifest.name, "Bowser Shield");
    assert!(!package.code("rules/starter.srl").is_empty());
    let mut catalog = Catalog::open(&profile.0, false);
    catalog.install(package).unwrap();
    let p = catalog.active().next().unwrap().clone();
    let mut state = catalog.load_rules(&p).unwrap();
    assert!(state.enabled.contains("starter"));
    assert!(state.compile(&p).unwrap().is_some());
    state = state
        .update(
            &p,
            "updateEnabledRulesets",
            &value!({"disableRulesetIds":["starter"]}),
        )
        .unwrap();
    assert!(state.compile(&p).unwrap().is_none());
    let rule = value!({"id":10,"action":{"type":"block"},"condition":{
        "domainType":"thirdParty","resourceTypes":["script"],"requestDomains":["example.org"]
    }});
    let allow = value!({"id":11,"priority":3,"action":{"type":"allowAllRequests"},
        "condition":{"resourceTypes":["main_frame"],"requestDomains":["blog.example.com"]}});
    state = state
        .update(&p, "updateDynamicRules", &value!({"addRules":[allow,rule]}))
        .unwrap();
    let compiled: Value = serde_json::from_slice(&state.compile(&p).unwrap().unwrap()).unwrap();
    assert_eq!(compiled[0]["action"]["type"], "block");
    assert_eq!(compiled[0]["trigger"]["load-type"], value!(["third-party"]));
    assert_eq!(compiled[0]["trigger"]["resource-type"], value!(["script"]));
    assert_eq!(compiled[1]["action"]["type"], "ignore-previous-rules");
    assert!(
        compiled[1]["trigger"]["if-top-url"][0]
            .as_str()
            .unwrap()
            .contains("blog\\.example\\.com")
    );
    assert!(
        state
            .update(&p, "updateDynamicRules", &value!({"addRules":[rule]}))
            .is_err()
    );
    assert!(
        state
            .update(
                &p,
                "updateEnabledRulesets",
                &value!({"disableRulesetIds":["unknown"]})
            )
            .is_err()
    );
    catalog.save_rules(&p, &state).unwrap();
    let reloaded = Catalog::open(&profile.0, false);
    let loaded = reloaded.load_rules(&p).unwrap();
    assert_eq!(loaded.dynamic, state.dynamic);
    assert!(loaded.enabled.is_empty());
    assert!(
        loaded
            .update(&p, "updateDynamicRules", &value!({"removeRuleIds":[10,11]}))
            .unwrap()
            .compile(&p)
            .unwrap()
            .is_none()
    );
    let file = catalog.network_file(&p.id);
    assert!(file.exists());
    catalog.set(&p.id, None).unwrap();
    assert!(!file.exists());
}

#[test]
fn refuse_unsupported_rules_instead_of_widening_their_scope() {
    let source = Sandbox::new();
    source.file("manifest.json",r#"{
        "manifest_version":3, "name":"Rules", "version":"1", "permissions":["declarativeNetRequest"],
        "declarative_net_request":{"rule_resources":[{"path":"rules.json","id":"rules","enabled":true}]}
    }"#);
    let rule = value!({"id":1,"action":{"type":"block"},"condition":{"urlFilter":"/ad-slot/"}});
    let load = |rules: Value| {
        source.file("rules.json", &rules.to_string());
        Package::prepare(&source.0, &source.0, false)
    };
    assert!(load(value!([rule])).is_ok());
    assert!(load(value!([rule, rule])).is_err());
    for change in [
        value!({"regexFilter":"(.*)+"}),
        value!({"excludedResourceTypes":["script"]}),
        value!({"initiatorDomains":[]}),
        value!({"requestDomains":["a", "example.org/other"]}),
        value!({"urlFilter":"abc", "requestDomains":["example.org"]}),
        value!({"resourceTypes":["unknown"]}),
        value!({"resourceTypes":[]}),
        value!({"domainType":"sometimes"}),
        value!({"urlFilter":"||unsafe|"}),
    ] {
        let mut bad = rule.clone();
        bad["condition"] = change;
        assert!(load(value!([bad])).is_err(), "{bad}");
    }
    for action in ["redirect", "modifyHeaders", "allowAllRequests"] {
        let mut bad = rule.clone();
        bad["action"]["type"] = value!(action);
        assert!(load(value!([bad])).is_err());
    }
}
