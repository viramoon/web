use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn main() {
    println!("cargo:rerun-if-env-changed=FERTILE_BUILD_VERSION");
    let version = match std::env::var("FERTILE_BUILD_VERSION") {
        Ok(value) => {
            assert!(
                value.split('.').count() == 3
                    && value.split('.').all(|part| {
                        !part.is_empty()
                            && (part == "0" || !part.starts_with('0'))
                            && part.bytes().all(|byte| byte.is_ascii_digit())
                    }),
                "FERTILE_BUILD_VERSION must be a numeric major.minor.patch"
            );
            value
        }
        Err(std::env::VarError::NotPresent) => env!("CARGO_PKG_VERSION").to_owned(),
        Err(std::env::VarError::NotUnicode(_)) => panic!("invalid FERTILE_BUILD_VERSION"),
    };
    println!("cargo:rustc-env=WEB_BUILD_VERSION={version}");
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    println!("cargo:rerun-if-changed=migrations");
    let mut refs = vec!["HEAD".to_owned(), "packed-refs".to_owned()];
    if let Some(branch) = git(&["symbolic-ref", "--quiet", "HEAD"]) {
        refs.push(branch);
    }
    for reference in refs {
        if let Some(path) = git(&[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            &reference,
        ]) {
            // Works for ordinary checkouts, linked worktrees and submodule gitfiles.
            if reference != "packed-refs" || std::path::Path::new(&path).exists() {
                println!("cargo:rerun-if-changed={path}");
            }
        }
    }
    let sha = git(&["rev-parse", "--verify", "HEAD"])
        .or_else(|| std::env::var("GITHUB_SHA").ok())
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=WEB_GIT_SHA={sha}");
}
