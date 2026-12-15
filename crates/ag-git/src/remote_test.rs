//! Reading and checking the remote addresses the host records.

use std::path::Path;
use std::process::Command;

use tempfile::tempdir;

use super::{RemoteAddresses, RemoteConfig, check_recorded_address, origin_addresses};
use crate::GitError;

fn git(repo: &Path, arguments: &[&str]) {
    let status = Command::new("git")
        .args(arguments)
        .current_dir(repo)
        .status()
        .expect("git runs");
    assert!(status.success(), "a Git setup command failed");
}

#[tokio::test]
async fn a_repository_without_origin_has_no_addresses() {
    // Arrange
    let directory = tempdir().expect("directory");
    git(directory.path(), &["init", "-q"]);
    git(
        directory.path(),
        &["remote", "add", "upstream", "https://example.com/r.git"],
    );

    // Act
    let addresses = origin_addresses(directory.path().to_path_buf()).await;

    // Assert
    assert_eq!(addresses.expect("read"), None);
}

#[tokio::test]
async fn origin_addresses_are_read_with_a_relative_path_made_absolute() {
    // Arrange: `origin` fetches from a relative path and pushes over SSH
    // and to that path.
    let directory = tempdir().expect("directory");
    let local = directory.path().join("local");
    std::fs::create_dir(&local).expect("local");
    git(&local, &["init", "-q"]);
    git(&local, &["remote", "add", "origin", "../origin.git"]);
    git(
        &local,
        &[
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            "git@example.com:o/r.git",
        ],
    );
    git(
        &local,
        &[
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            "../origin.git",
        ],
    );

    // Act
    let addresses = origin_addresses(local.clone())
        .await
        .expect("read")
        .expect("origin");

    // Assert
    let absolute = local.join("../origin.git").to_string_lossy().into_owned();
    assert_eq!(
        addresses,
        RemoteAddresses {
            fetch_url: absolute.clone(),
            push_urls: vec!["git@example.com:o/r.git".to_string(), absolute],
        }
    );
    assert!(addresses.reaches_this_machine());
}

#[tokio::test]
async fn an_origin_address_the_host_does_not_speak_is_an_error() {
    // Arrange
    let directory = tempdir().expect("directory");
    git(directory.path(), &["init", "-q"]);
    git(
        directory.path(),
        &["remote", "add", "origin", "ext::sh -c true"],
    );

    // Act
    let addresses = origin_addresses(directory.path().to_path_buf()).await;

    // Assert
    assert!(matches!(addresses, Err(GitError::OutputParse(_))));
}

#[test]
fn local_paths_and_loopback_hosts_reach_this_machine() {
    // Arrange
    let remote = |url: &str| RemoteAddresses {
        fetch_url: url.to_string(),
        push_urls: vec![url.to_string()],
    };

    // Act, Assert
    for url in [
        "https://example.com/r.git",
        "ssh://git@example.com/r.git",
        "git@example.com:o/r.git",
    ] {
        assert!(!remote(url).reaches_this_machine(), "{url} is remote");
    }
    assert!(remote("/srv/r.git").reaches_this_machine());
    assert!(remote("r.git").reaches_this_machine());
    for url in [
        "ssh://localhost/r.git",
        "ssh://git@LOCALHOST:22/r.git",
        "git@127.0.0.1:o/r.git",
        "ssh://[::1]/r.git",
        "ssh://0.0.0.0/r.git",
        "https://dev.localhost/r.git",
    ] {
        assert!(remote(url).reaches_this_machine(), "{url} is this machine");
    }
    let mixed = RemoteAddresses {
        fetch_url: "https://example.com/r.git".to_string(),
        push_urls: vec![
            "/srv/r.git".to_string(),
            "git@example.com:o/r.git".to_string(),
        ],
    };
    assert_eq!(
        mixed.local_paths().collect::<Vec<_>>(),
        [std::path::Path::new("/srv/r.git")]
    );
}

#[test]
fn every_spelling_of_this_machine_reaches_this_machine() {
    // Arrange
    let remote = |url: &str| RemoteAddresses {
        fetch_url: "https://example.com/r.git".to_string(),
        push_urls: vec![url.to_string()],
    };
    let spellings = [
        // Short, decimal, hexadecimal, and octal IPv4 forms.
        "ssh://127.1/r.git",
        "ssh://127.0.1/r.git",
        "ssh://0x7f.1/r.git",
        "ssh://0X7F.0.0.1/r.git",
        "ssh://2130706433/r.git",
        "ssh://0x7f000001/r.git",
        "ssh://017700000001/r.git",
        "ssh://0177.0.0.1/r.git",
        "ssh://127.0x1/r.git",
        "ssh://127.255.255.254/r.git",
        "ssh://0/r.git",
        "ssh://0.0/r.git",
        "ssh://4294967296/r.git",
        "ssh://0x17f000001/r.git",
        "git@127.1:o/r.git",
        // Names, with a trailing dot or in capitals.
        "ssh://localhost./r.git",
        "ssh://LocalHost/r.git",
        "ssh://dev.localhost./r.git",
        "git@localhost.:o/r.git",
        // IPv6 loopback, unspecified, and IPv4 inside IPv6.
        "ssh://[::]/r.git",
        "ssh://[0:0:0:0:0:0:0:1]/r.git",
        "ssh://[::ffff:127.0.0.1]/r.git",
        "ssh://git@[::ffff:127.0.0.1]:22/r.git",
        "ssh://[::ffff:7f00:1]/r.git",
        "ssh://[::ffff:0.0.0.0]/r.git",
        "ssh://[::127.0.0.1]/r.git",
        "ssh://[::1%25lo0]/r.git",
        // Forms Git decodes or takes apart before the SSH client sees them.
        "ssh://lo%63alhost/r.git",
        "ssh://%31%32%37.1/r.git",
        "ssh://user%40other@127.0.0.1/r.git",
        "ssh://127.0.0.1:22/r.git",
        "ssh://127.0.0.1:/r.git",
        "ssh://127.0.0.1: 22/r.git",
        "ssh://git@127.0.0.1:+22/r.git",
        "ssh://127.0.0.1:-0/r.git",
        "ssh://127.0.0.1",
        "https://[::1]:8443/r.git",
        "https://git@[::ffff:127.0.0.1]/r.git",
        "git@[127.1]:o/r.git",
        "[git@127.1]:o/r.git",
        "a@b@127.0.0.1:o/r.git",
        "git@127.0.0.1:o/r@x.git",
        "https://127.1/r.git",
        // The brackets Git reads anywhere in the address and what it drops.
        "ssh://example.com/p@[127.0.0.1]/r.git",
        "ssh://example.com/p@[::ffff:127.0.0.1]/r.git",
        "example.com:p@[127.0.0.1]:r.git",
        "ssh://[::1]@example.com/r.git",
        "[127.0.0.1]@example.com:o/r.git",
        "ssh://[127.0.0.1]junk/r.git",
        "ssh://[::1]x:22/r.git",
        "ssh://u@[::1]x/r.git",
        // A host that is not in brackets, empty, or an IPv6 address.
        "ssh://::1/r.git",
        "ssh://::ffff:127.0.0.1/r.git",
        "ssh:///r.git",
        "ssh://user@/r.git",
        ":o/r.git",
        "user@:o/r.git",
        // An HTTP host is read as curl does, before it is decoded.
        "https://example.com%2f@127.0.0.1:1/r.git",
        "https://127.0.0.1?x/r.git",
        "https://127.0.0.1#x",
        "https://127.0.0.1#@example.com:1/r.git",
        "https://lo%63alhost/r.git",
        // Forms the BSD resolvers read more leniently.
        "ssh://0x7f.0x.1/r.git",
        "ssh://0x.0/r.git",
        "ssh://0x/r.git",
        "ssh://[::ffff:127.0.0.01]/r.git",
        "ssh://[::ffff:000.000.000.000]/r.git",
        "ssh://[::00001]/r.git",
        "ssh://[0:0:0:0:0:0:0:00001]/r.git",
        "ssh://0127.0.0.1/r.git",
        "ssh://git@00127.0.0.1:22/r.git",
        "git@0127.0.0.1:o/r.git",
        "ssh://127.00.00.001/r.git",
        // The loopback interface's own link-local address.
        "ssh://[fe80::1%25lo0]/r.git",
        "ssh://[fe80::1%251]/r.git",
        "https://[fe80::1%25lo0]/r.git",
        // A host the SSH client reads as an address of its own.
        "ssh://[ssh://127.0.0.1:22/x]/r.git",
        "ssh://[ssh://example.com/x]/r.git",
    ];

    // Act, Assert
    for (index, url) in spellings.into_iter().enumerate() {
        assert!(
            remote(url).reaches_this_machine(),
            "spelling {index} reaches this machine"
        );
    }
}

#[test]
fn other_hosts_do_not_reach_this_machine() {
    // Arrange
    let remote = |url: &str| RemoteAddresses {
        fetch_url: url.to_string(),
        push_urls: vec![url.to_string()],
    };
    let others = [
        "ssh://128.0.0.1/r.git",
        "ssh://126.255.255.255/r.git",
        "ssh://0x80.1/r.git",
        "ssh://2130706431/r.git",
        "ssh://1.2.3.4.5/r.git",
        "ssh://127.0.0.256/r.git",
        "ssh://127.1.2.3.4/r.git",
        "ssh://127..1/r.git",
        "ssh://127.0.0.1../r.git",
        "ssh://08/r.git",
        "ssh://0xg/r.git",
        "ssh://0x.0xg/r.git",
        "ssh://127.0.0.1:x/r.git",
        "ssh://127.0.0.1:65536/r.git",
        "ssh://127.0.0.1:-5/r.git",
        "ssh://010.0.0.1/r.git",
        "ssh://0300.0.0.1/r.git",
        "ssh://256.0.0.1/r.git",
        "ssh://+1.0.0.1/r.git",
        "https://127.example.com/r.git",
        "ssh://[fe80::1%25en0]/r.git",
        "ssh://127.0.0.1:+/r.git",
        "https://[2001:db8::1]:8443/r.git",
        "ssh://127.0.0.1:22:33/r.git",
        "ssh://a:b@127.0.0.1:22/r.git",
        "ssh://[example.com]@127.0.0.1/r.git",
        "https://localhost:pw%2f@example.com/r.git",
        "https://example.com/r.git?host=127.0.0.1",
        "https://example.com/p@127.0.0.1",
        "ssh://example.com/p@127.0.0.1",
        "ssh://+1/r.git",
        "ssh://-1/r.git",
        "ssh://256.1.1/r.git",
        "ssh://16777216.1/r.git",
        "ssh://[::2]/r.git",
        "ssh://[2001:db8::1]/r.git",
        "ssh://[::ffff:8.8.8.8]/r.git",
        "ssh://[not-an-address]/r.git",
        "ssh://notlocalhost/r.git",
        "ssh://localhost.example.com/r.git",
        "ssh://example.com/localhost/r.git",
        "ssh://example.com/r.git?host=127.0.0.1",
        "ssh://example.com%2f127.0.0.1/r.git",
        "ssh://example.com%zz/r.git",
        "ssh://example.com%2/r.git",
        "ssh://example.com%/r.git",
        "ssh://%+f/r.git",
        "git@example.com:127.0.0.1/r.git",
        "a:b@127.0.0.1:o/r.git",
    ];

    // Act, Assert
    for (index, url) in others.into_iter().enumerate() {
        assert!(
            !remote(url).reaches_this_machine(),
            "address {index} is another machine"
        );
    }
}

#[test]
fn recorded_addresses_must_be_spoken_and_absolute_when_local() {
    // Arrange
    let accepted = [
        "https://example.com/r.git",
        "git@example.com:o/r.git",
        "/srv/r.git",
    ];
    let refused = [
        "",
        "r.git",
        "../r.git",
        "http://user:secret@example.com/r.git",
        "file:///srv/r.git",
        "/srv/r.git\n",
        "-upload-pack=x",
    ];

    // Act, Assert
    for url in accepted {
        assert!(check_recorded_address(url).is_ok(), "{url} was refused");
    }
    for url in refused {
        let refusal = check_recorded_address(url);
        assert!(matches!(refusal, Err(GitError::OutputParse(_))));
        assert!(
            !refusal.expect_err("refused").to_string().contains("secret"),
            "a refusal showed a token"
        );
    }
}

#[test]
fn a_local_path_under_a_root_is_found_through_parents_and_links() {
    // Arrange
    let directory = tempfile::tempdir().expect("directory");
    let root = directory.path().join("project");
    let outside = directory.path().join("outside");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::create_dir_all(&outside).expect("outside");
    let link = outside.join("into-project");
    std::os::unix::fs::symlink(&root, &link).expect("link");
    let remote = |url: &Path| RemoteAddresses {
        fetch_url: "https://example.com/r.git".to_string(),
        push_urls: vec![url.to_string_lossy().into_owned()],
    };
    let roots = [root.as_path()];

    // Act, Assert
    assert!(remote(&root.join(".git/planted.git")).has_local_path_under(&roots));
    assert!(remote(&outside.join("../project/planted.git")).has_local_path_under(&roots));
    assert!(remote(&link.join("planted.git")).has_local_path_under(&roots));
    assert!(!remote(&outside.join("origin.git")).has_local_path_under(&roots));
    assert!(!remote(Path::new("planted.git")).has_local_path_under(&roots));
    assert!(
        remote(Path::new("project/planted.git")).has_local_path_under(&[Path::new("./project")])
    );
}

#[test]
fn displayed_text_writes_out_control_and_invisible_characters_and_keeps_the_rest() {
    // Arrange
    let text =
        "Ada <ada@example.com>\u{1b}[2J\n\u{202e}gpj\u{200b}.\u{feff}\u{2028}\u{ad}\u{e0041}é";

    // Act
    let shown = RemoteAddresses::display_text(text);

    // Assert
    assert_eq!(
        shown,
        "Ada <ada@example.com>\\u{1b}[2J\\u{a}\\u{202e}gpj\\u{200b}.\\u{feff}\\u{2028}\\u{ad}\\\
         u{e0041}é"
    );
}

#[test]
fn a_displayed_address_hides_credentials_and_control_characters() {
    // Arrange
    let long = format!("https://example.com/{}.git", "a".repeat(400));

    // Act
    let shown = [
        RemoteAddresses::display_address("https://user:token@example.com/r.git"),
        RemoteAddresses::display_address("ssh://git@example.com/r.git"),
        RemoteAddresses::display_address("/srv/\u{1b}[2Jr\n.git"),
        RemoteAddresses::display_address(&long),
        RemoteAddresses::display_address("https://example.com/\u{202e}gpj.\u{200b}r\u{feff}.git"),
    ];

    // Assert
    assert_eq!(shown[0], "https://<redacted>@example.com/r.git");
    assert_eq!(shown[1], "ssh://git@example.com/r.git");
    assert_eq!(shown[2], "/srv/\\u{1b}[2Jr\\u{a}.git");
    assert_eq!(shown[3], long);
    assert_eq!(
        shown[4],
        "https://example.com/\\u{202e}gpj.\\u{200b}r\\u{feff}.git"
    );
}

#[test]
fn a_boolean_is_true_as_git_reads_one() {
    // Arrange: an entry without a value is true, as Git lists it.
    let listed = |value: Option<&str>| {
        let entry = value.map_or_else(
            || "remote.origin.mirror\0".to_string(),
            |value| format!("remote.origin.mirror\n{value}\0"),
        );

        RemoteConfig::parse(&entry).mirror
    };

    // Act
    let truthy = [
        None,
        Some("true"),
        Some("Yes"),
        Some("on"),
        Some("2"),
        Some(" 1 "),
        Some("1k"),
        Some("2M"),
    ]
    .map(listed);
    let falsy = [
        Some("false"),
        Some("no"),
        Some("off"),
        Some("0"),
        Some("0g"),
        Some(""),
        Some("maybe"),
    ]
    .map(listed);

    // Assert
    assert_eq!(truthy, [true; 8]);
    assert_eq!(falsy, [false; 7]);
}

#[test]
fn the_last_mirror_entry_decides_and_any_vcs_entry_names_a_helper() {
    // Arrange
    let listing = "remote.origin.mirror\ntrue\0remote.origin.mirror\nfalse\0remote.origin.vcs\n\0";

    // Act
    let config = RemoteConfig::parse(listing);

    // Assert
    assert!(!config.mirror);
    assert!(config.helper);
    assert!(!config.is_configured());
}

#[tokio::test]
async fn origin_addresses_follow_insteadof_and_a_change_between_two_reads() {
    // Arrange
    let directory = tempdir().expect("directory");
    git(directory.path(), &["init", "-q"]);
    git(directory.path(), &["remote", "add", "origin", "ex:o/r.git"]);
    let read = || origin_addresses(directory.path().to_path_buf());
    let plain = read().await.expect("read").expect("origin");

    // Act
    git(
        directory.path(),
        &["config", "url.https://example.com/.insteadOf", "ex:"],
    );
    let rewritten = read().await.expect("read").expect("origin");
    git(
        directory.path(),
        &[
            "config",
            "remote.origin.pushurl",
            "ssh://git@example.com/p.git",
        ],
    );
    let pushed_elsewhere = read().await.expect("read").expect("origin");

    // Assert
    assert_eq!(plain.fetch_url, "ex:o/r.git");
    assert_eq!(rewritten.fetch_url, "https://example.com/o/r.git");
    assert_eq!(rewritten.push_urls, ["https://example.com/o/r.git"]);
    assert_eq!(pushed_elsewhere.push_urls, ["ssh://git@example.com/p.git"]);
}
