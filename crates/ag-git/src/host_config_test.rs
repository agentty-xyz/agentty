//! Tests of the configuration listing that finds the hooks host Git would
//! run, and of the cache that reuses it while its files are unchanged.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tempfile::tempdir;

use super::{
    ConfigurationEntry, ListingCache, ListingKey, MAX_LISTINGS, Stamp, hook_event_keys,
    include_target, is_configuration_variable, is_include, parse_listing, unread_includes,
    watched_files,
};

#[test]
fn files_that_includes_name_but_git_did_not_read_are_listed_once_each() {
    // Arrange
    let root = tempdir().expect("root");
    let home = root.path().join("home");
    fs::create_dir(&home).expect("home");
    let global = home.join(".gitconfig");
    let read = home.join("read.cfg");
    let unread = home.join("unread.cfg");
    for file in [&global, &read, &unread] {
        fs::write(file, "").expect("configuration file");
    }
    let listing = [
        (&global, "include.path\nread.cfg"),
        (&read, "core.bare\nfalse"),
        (&global, "includeif.gitdir:/elsewhere/.path\nunread.cfg"),
        (&global, "includeif.gitdir:/missing/.path\nmissing.cfg"),
        (&global, "include.path\n~other/x.cfg"),
    ]
    .iter()
    .map(|(origin, entry)| format!("file:{}\0{entry}\0", origin.display()))
    .collect::<Vec<_>>()
    .concat()
    .into_bytes();
    let key = key(root.path(), &[("HOME", &home)]);

    // Act
    let first = unread_includes(std::slice::from_ref(&listing), &key, &BTreeSet::new());
    let after_listing = unread_includes(&[listing], &key, &BTreeSet::from([unread.clone()]));

    // Assert
    assert_eq!(first, BTreeSet::from([unread]));
    assert_eq!(after_listing, BTreeSet::new());
}

/// A start time after every fixture file changed, so listings are kept.
fn settled() -> SystemTime {
    SystemTime::now() + Duration::from_secs(60)
}

/// A key for `directory` whose environment is exactly `environment`.
fn key(directory: &Path, environment: &[(&str, &Path)]) -> ListingKey {
    ListingKey {
        directory: directory.to_path_buf(),
        environment: environment
            .iter()
            .map(|(name, value)| (OsString::from(name), value.as_os_str().to_os_string()))
            .collect(),
    }
}

/// An entry read from `origin` with `value`.
fn entry(key: &str, origin: Option<&Path>, value: Option<&str>) -> ConfigurationEntry {
    ConfigurationEntry {
        key: key.as_bytes().to_vec(),
        origin: origin.map(Path::to_path_buf),
        value: value.map(|value| value.as_bytes().to_vec()),
    }
}

#[test]
fn a_listing_parses_into_keys_values_and_the_files_they_came_from() {
    // Arrange
    let stdout = b"file:/home/user/.gitconfig\0hook.lint.event\npre-commit\0\
file:.git/config\0core.bare\nfalse\0\
command line:\0core.novalue\0\
file:/home/user/.gitconfig\0user.name\nTwo\nLines\0";

    // Act
    let entries = parse_listing(stdout, Path::new("/work/repo"));

    // Assert
    assert_eq!(
        entries,
        [
            entry(
                "hook.lint.event",
                Some(Path::new("/home/user/.gitconfig")),
                Some("pre-commit")
            ),
            entry(
                "core.bare",
                Some(Path::new("/work/repo/.git/config")),
                Some("false")
            ),
            entry("core.novalue", None, None),
            entry(
                "user.name",
                Some(Path::new("/home/user/.gitconfig")),
                Some("Two\nLines")
            ),
        ]
    );
}

#[test]
fn every_hook_name_an_event_or_a_command_defines_is_cleared_once() {
    // Arrange
    let entries = [
        entry("hook.lint.event", None, Some("pre-commit")),
        entry("hook.lint.event", None, Some("pre-push")),
        entry("hook.lint.command", None, Some("lint")),
        entry("hook.My Hook.v2.command", None, Some("run")),
        entry("hook..event", None, Some("post-commit")),
        entry("hook.only-enabled.enabled", None, Some("true")),
        entry("hook.jobs", None, Some("4")),
        entry("hook.event", None, Some("pre-commit")),
        entry("core.hookspath", None, Some("/dev/null")),
    ];

    // Act
    let keys = hook_event_keys(&entries);

    // Assert
    assert_eq!(
        keys,
        [
            OsString::from("hook..event"),
            OsString::from("hook.My Hook.v2.event"),
            OsString::from("hook.lint.event"),
        ]
    );
}

#[cfg(unix)]
#[test]
fn a_hook_name_that_is_not_utf8_is_cleared_byte_for_byte() {
    // Arrange
    let entries = [ConfigurationEntry {
        key: b"hook.\xff.event".to_vec(),
        origin: None,
        value: Some(b"post-commit".to_vec()),
    }];

    // Act
    let keys = hook_event_keys(&entries);

    // Assert
    assert_eq!(
        keys,
        [<OsString as std::os::unix::ffi::OsStringExt>::from_vec(
            b"hook.\xff.event".to_vec()
        )]
    );
}

#[test]
fn includes_resolve_as_git_resolves_them() {
    // Arrange
    let home = Path::new("/home/user");
    let origin = Path::new("/etc/git/config");

    // Act
    let resolved = [
        include_target(b"~", Some(origin), Some(home)),
        include_target(b"~/hooks.cfg", Some(origin), Some(home)),
        include_target(b"/abs/hooks.cfg", None, None),
        include_target(b"sub/hooks.cfg", Some(origin), None),
    ];
    let unresolved = [
        include_target(b"~", Some(origin), None),
        include_target(b"~/hooks.cfg", Some(origin), None),
        include_target(b"~other/hooks.cfg", Some(origin), Some(home)),
        include_target(b"%(prefix)/etc/hooks.cfg", Some(origin), Some(home)),
        include_target(b"relative.cfg", None, Some(home)),
        include_target(b"relative.cfg", Some(Path::new("/")), Some(home)),
    ];

    // Assert
    assert_eq!(
        resolved,
        [
            Some(PathBuf::from("/home/user")),
            Some(PathBuf::from("/home/user/hooks.cfg")),
            Some(PathBuf::from("/abs/hooks.cfg")),
            Some(PathBuf::from("/etc/git/sub/hooks.cfg")),
        ]
    );
    assert_eq!(unresolved, [None, None, None, None, None, None]);
}

#[test]
fn include_keys_are_plain_and_conditional_paths() {
    // Act / Assert
    assert!(is_include(b"include.path"));
    assert!(is_include(b"includeif.gitdir:~/work/.path"));
    assert!(is_include(b"includeif.onbranch:main.path"));
    assert!(!is_include(b"include.other"));
    assert!(!is_include(b"core.path"));
}

#[test]
fn a_listing_watches_its_files_includes_and_where_new_configuration_would_appear() {
    // Arrange
    let root = tempdir().expect("root");
    let directory = root.path().join("repo");
    let home = root.path().join("home");
    let global = home.join(".gitconfig");
    let entries = [
        entry("include.path", Some(&global), Some("~/hooks.cfg")),
        entry(
            "includeif.onbranch:wt/**.path",
            Some(&global),
            Some("branch.cfg"),
        ),
        entry("hook.lint.event", Some(&global), Some("pre-commit")),
        entry("core.novalue", None, None),
    ];

    // Act
    let watched = watched_files(&entries, &key(&directory, &[("HOME", &home)]));

    // Assert
    let mut expected = vec![
        global,
        home.join("hooks.cfg"),
        home.join("branch.cfg"),
        home.join(".config/git/config"),
        directory.join(".git"),
        directory.join("config.worktree"),
        directory.join("config"),
    ];
    expected.sort();
    assert_eq!(watched, Some(expected));
}

#[test]
fn named_configuration_files_replace_the_default_global_locations() {
    // Arrange
    let root = tempdir().expect("root");
    let directory = root.path().join("repo");
    fs::create_dir(&directory).expect("repository");
    let git_dir = root.path().join("admin");
    fs::create_dir(&git_dir).expect("worktree administration");
    fs::write(git_dir.join("commondir"), "../common\n").expect("common directory");
    let common_config = git_dir.join("../common/config");
    fs::write(
        directory.join(".git"),
        format!("gitdir: {}\n", git_dir.display()),
    )
    .expect("worktree link");
    let xdg = root.path().join("xdg");
    let home = root.path().join("home");
    let global = root.path().join("global");
    let system = root.path().join("system");

    // Act
    let with_xdg = watched_files(
        &[],
        &key(&directory, &[("HOME", &home), ("XDG_CONFIG_HOME", &xdg)]),
    );
    let with_named = watched_files(
        &[],
        &key(
            &directory,
            &[
                ("GIT_CONFIG_GLOBAL", &global),
                ("GIT_CONFIG_SYSTEM", &system),
            ],
        ),
    );
    let without_home = watched_files(&[], &key(&directory, &[]));

    // Assert
    let sorted = |mut paths: Vec<PathBuf>| {
        paths.sort();

        Some(paths)
    };
    assert_eq!(
        with_xdg,
        sorted(vec![
            xdg.join("git/config"),
            home.join(".gitconfig"),
            directory.join(".git"),
            git_dir.join("config.worktree"),
            common_config.clone(),
        ])
    );
    assert_eq!(
        with_named,
        sorted(vec![
            global,
            system,
            directory.join(".git"),
            git_dir.join("config.worktree"),
            common_config.clone(),
        ])
    );
    assert_eq!(
        without_home,
        sorted(vec![
            directory.join(".git"),
            git_dir.join("config.worktree"),
            common_config,
        ])
    );
}

#[test]
fn a_listing_with_an_include_the_host_cannot_locate_is_never_watched() {
    // Arrange
    let directory = Path::new("/work/repo");
    let origin = Path::new("/home/user/.gitconfig");
    let other_user = [entry("include.path", Some(origin), Some("~other/x.cfg"))];
    let without_value = [entry("include.path", Some(origin), None)];

    // Act
    let watched = [
        watched_files(&other_user, &key(directory, &[])),
        watched_files(&without_value, &key(directory, &[])),
    ];

    // Assert
    assert_eq!(watched, [None, None]);
}

#[test]
fn stamps_tell_files_directories_absence_and_unreadable_paths_apart() {
    // Arrange
    let root = tempdir().expect("root");
    let file = root.path().join("config");
    fs::write(&file, "[core]\n").expect("file");

    // Act
    let file_stamp = Stamp::read(&file);
    let directory_stamp = Stamp::read(root.path());
    let absent = Stamp::read(&root.path().join("missing"));
    let below_file = Stamp::read(&file.join("below"));

    // Assert
    assert!(
        matches!(file_stamp, Some(Stamp::File { length: 7, .. })),
        "{file_stamp:?}"
    );
    assert!(
        matches!(directory_stamp, Some(Stamp::Directory { .. })),
        "{directory_stamp:?}"
    );
    assert_eq!(absent, Some(Stamp::Absent));
    assert_eq!(below_file, None);
    let file_stamp = file_stamp.expect("file stamp");
    assert!(file_stamp.changed_after(SystemTime::UNIX_EPOCH));
    assert!(!file_stamp.changed_after(settled()));
    assert!(!Stamp::Absent.changed_after(SystemTime::UNIX_EPOCH));
    assert!(
        !directory_stamp
            .expect("directory stamp")
            .changed_after(SystemTime::UNIX_EPOCH)
    );
}

#[test]
fn a_listing_is_reused_until_a_file_it_depends_on_changes() {
    // Arrange
    let root = tempdir().expect("root");
    let global = root.path().join("global");
    fs::write(&global, "[hook \"lint\"]\n").expect("global");
    let key = key(root.path(), &[("GIT_CONFIG_GLOBAL", &global)]);
    let stdout = format!("file:{}\0hook.lint.event\npre-commit\0", global.display());
    let cache = ListingCache::new();

    // Act
    let listed = cache.remember(key.clone(), settled(), &[stdout.into_bytes()]);
    let reused = cache.hook_event_keys(&key);
    fs::write(&global, "[hook \"lint\"]\n\tevent = pre-push\n").expect("changed global");
    let after_change = cache.hook_event_keys(&key);

    // Assert
    assert_eq!(listed, [OsString::from("hook.lint.event")]);
    assert_eq!(reused, Some(listed));
    assert_eq!(after_change, None);
}

#[test]
fn a_new_configuration_file_invalidates_a_listing_that_saw_none() {
    // Arrange
    let root = tempdir().expect("root");
    let global = root.path().join("global");
    let key = key(root.path(), &[("GIT_CONFIG_GLOBAL", &global)]);
    let cache = ListingCache::new();
    cache.remember(key.clone(), settled(), &[]);

    // Act
    let before = cache.hook_event_keys(&key);
    fs::write(&global, "[hook \"lint\"]\n").expect("new global");
    let after = cache.hook_event_keys(&key);

    // Assert
    assert_eq!(before, Some(Vec::new()));
    assert_eq!(after, None);
}

#[test]
fn a_listing_of_files_that_just_changed_or_cannot_be_watched_is_not_kept() {
    // Arrange
    let root = tempdir().expect("root");
    let global = root.path().join("global");
    fs::write(&global, "").expect("global");
    let below_file = global.join("below-a-file");
    let recent = key(root.path(), &[("GIT_CONFIG_GLOBAL", &global)]);
    let unreadable = key(root.path(), &[("GIT_CONFIG_GLOBAL", &below_file)]);
    let unresolved = key(&root.path().join("other"), &[]);
    let cache = ListingCache::new();

    // Act
    let listed = cache.remember(recent.clone(), SystemTime::now(), &[]);
    cache.remember(unreadable.clone(), settled(), &[]);
    cache.remember(
        unresolved.clone(),
        settled(),
        &[b"command line:\0include.path\nrelative.cfg\0".to_vec()],
    );

    // Assert
    assert_eq!(listed, Vec::<OsString>::new());
    assert_eq!(cache.hook_event_keys(&recent), None);
    assert_eq!(cache.hook_event_keys(&unreadable), None);
    assert_eq!(cache.hook_event_keys(&unresolved), None);
}

#[test]
fn the_cache_starts_again_past_its_bound() {
    // Arrange
    let root = tempdir().expect("root");
    let global = root.path().join("absent-global");
    let keys = (0..=MAX_LISTINGS)
        .map(|index| {
            key(
                &root.path().join(index.to_string()),
                &[("GIT_CONFIG_GLOBAL", &global)],
            )
        })
        .collect::<Vec<_>>();
    let cache = ListingCache::new();

    // Act
    for key in &keys {
        cache.remember(key.clone(), settled(), &[]);
    }
    cache.remember(keys[MAX_LISTINGS].clone(), settled(), &[]);

    // Assert
    assert_eq!(cache.hook_event_keys(&keys[0]), None);
    assert_eq!(cache.hook_event_keys(&keys[MAX_LISTINGS]), Some(Vec::new()));
}

#[test]
fn a_key_holds_the_configuration_variables_with_command_overrides_winning() {
    // Arrange
    let directory = Path::new("/work/repo");

    // Act
    let key = ListingKey::new(
        directory,
        vec![
            (OsString::from("HOME"), OsString::from("/override/home")),
            (OsString::from("GIT_CONFIG_KEY_9"), OsString::from("a.b")),
            (
                OsString::from("GIT_INDEX_FILE"),
                OsString::from("/tmp/index"),
            ),
        ],
    );

    // Assert
    assert_eq!(key.directory, directory);
    assert_eq!(
        key.variable("HOME"),
        Some(&OsString::from("/override/home"))
    );
    assert_eq!(
        key.variable("GIT_CONFIG_KEY_9"),
        Some(&OsString::from("a.b"))
    );
    assert_eq!(key.variable("GIT_INDEX_FILE"), None);
    assert!(
        key.environment
            .iter()
            .all(|(name, _)| is_configuration_variable(name))
    );
}

#[test]
fn configuration_variables_are_those_that_choose_configuration_files() {
    // Act / Assert
    assert!(is_configuration_variable(&OsString::from(
        "GIT_CONFIG_GLOBAL"
    )));
    assert!(is_configuration_variable(&OsString::from(
        "GIT_CONFIG_COUNT"
    )));
    assert!(is_configuration_variable(&OsString::from("HOME")));
    assert!(is_configuration_variable(&OsString::from("GIT_DIR")));
    assert!(!is_configuration_variable(&OsString::from(
        "GIT_INDEX_FILE"
    )));
    assert!(!is_configuration_variable(&OsString::from("PATH")));
}
