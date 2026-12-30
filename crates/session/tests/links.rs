//! This starts other programs, which would hold the files of parallel tests.
use std::{fs, path::Path, process::Command};
use stratapad_session::{History, Kept, Rules};

/// Make a second way to a folder, without the rights that links need on
/// Windows.
fn link(link: &Path, folder: &Path) {
    let run = |name: &str, args: &[&str], paths: [&Path; 2]| {
        Command::new(name).args(args).args(paths).status()
    };
    let made = run("cmd", &["/c", "mklink", "/J"], [link, folder]);
    let made = made.or_else(|_| run("ln", &["-s"], [folder, link]));
    assert!(made.unwrap().success());
}

#[test]
fn a_rule_holds_whichever_way_leads_to_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let history = History::new(dir.path().join("history"));
    let (real, other) = (dir.path().join("real"), dir.path().join("link"));
    fs::create_dir(&real).unwrap();
    link(&other, &real);
    fs::write(real.join("a.txt"), "secret").unwrap();
    for (rule, path) in [
        (other.clone(), &real),
        (real.clone(), &other),
        (other.join("*.txt"), &real),
    ] {
        let rules = Rules::new(vec![rule.to_string_lossy().into()]);
        let kept = history.keep(&path.join("a.txt"), &rules, None).unwrap();
        assert_eq!(kept, Kept::Excluded, "{rule:?}");
    }
}

#[test]
fn a_link_that_leads_nowhere_is_not_said_to_have_no_versions() {
    let dir = tempfile::tempdir().unwrap();
    let history = History::new(dir.path().join("history"));
    let (real, other) = (dir.path().join("real"), dir.path().join("link"));
    fs::create_dir(&real).unwrap();
    link(&other, &real);
    fs::remove_dir(&real).unwrap();
    for path in [other.join("a.txt"), other] {
        let error = history.versions(&path).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound, "{path:?}");
    }
}
