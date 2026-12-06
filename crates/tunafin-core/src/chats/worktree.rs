use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Worktree {
    pub path: PathBuf,
    pub branch: String,
}

pub fn create(directory: &Path, cwd: &Path, slug: &str) -> Result<Worktree> {
    create_in(directory, cwd, slug)
}

fn create_in(directory: &Path, cwd: &Path, slug: &str) -> Result<Worktree> {
    let root = PathBuf::from(run_git(cwd, &["rev-parse", "--show-toplevel"])?);
    let repo = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "worktree".into());
    let base = directory.join(repo);
    let name = unique_name(&base, &slugify(slug));
    let path = base.join(&name);
    let branch = format!("tunafin/{name}");
    std::fs::create_dir_all(&base).with_context(|| format!("creating {}", base.display()))?;
    let output = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["worktree", "add", "-b", &branch])
        .arg(&path)
        .arg("HEAD")
        .output()
        .with_context(|| format!("running git worktree add in {}", root.display()))?;
    if !output.status.success() {
        bail!("git worktree add: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(Worktree { path, branch })
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if !output.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn slugify(input: &str) -> String {
    let mut slug = String::new();
    let mut dash = false;
    for character in input.chars() {
        if character.is_alphanumeric() {
            for lower in character.to_lowercase() {
                slug.push(lower);
            }
            dash = false;
        } else if !slug.is_empty() && !dash {
            slug.push('-');
            dash = true;
        }
    }
    let slug = slug.trim_matches('-');
    let capped: String = slug.chars().take(40).collect();
    let capped = capped.trim_matches('-');
    if capped.is_empty() { "worktree".into() } else { capped.to_owned() }
}

fn unique_name(base: &Path, slug: &str) -> String {
    if !base.join(slug).exists() {
        return slug.to_owned();
    }
    for suffix in 2.. {
        let label = format!("-{suffix}");
        let room = 40usize.saturating_sub(label.len());
        let stem: String = slug.chars().take(room).collect();
        let stem = stem.trim_end_matches('-');
        let candidate = format!("{stem}{label}");
        if !base.join(&candidate).exists() {
            return candidate;
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    fn temporary(name: &str) -> PathBuf {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "tunafin-worktree-{name}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        path
    }

    fn repository(name: &str) -> PathBuf {
        let root = temporary(name);
        std::fs::create_dir_all(&root).unwrap();
        run_git(&root, &["init", "-q"]).unwrap();
        std::fs::write(root.join("tracked.txt"), "hello\n").unwrap();
        run_git(&root, &["add", "tracked.txt"]).unwrap();
        run_git(
            &root,
            &["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-q", "-m", "init"],
        )
        .unwrap();
        root.canonicalize().unwrap()
    }

    #[test]
    fn creates_a_branch_and_reuses_it_with_a_suffix() {
        let root = repository("create");
        let base = temporary("create-base");
        let worktree = create_in(&base, &root, "Feature One!").unwrap();
        assert_eq!(worktree.branch, "tunafin/feature-one");
        assert_eq!(worktree.path, base.join(root.file_name().unwrap()).join("feature-one"));
        assert!(worktree.path.join("tracked.txt").is_file());
        assert!(worktree.path.join(".git").is_file());

        let second = create_in(&base, &root, "Feature One!").unwrap();
        assert_eq!(second.branch, "tunafin/feature-one-2");
        assert!(second.path.join("tracked.txt").is_file());
    }

    #[test]
    fn slug_rules_lowercase_strip_and_cap() {
        assert_eq!(slugify("  Hello, World!! -- 2026  "), "hello-world-2026");
        assert_eq!(slugify("___"), "worktree");
        assert_eq!(slugify(&"a".repeat(80)).chars().count(), 40);
        let root = repository("slug");
        let base = temporary("slug-base");
        let worktree = create_in(&base, &root, "A Very Long Name That Goes On And On And On Forever").unwrap();
        let name = worktree.path.file_name().unwrap().to_string_lossy();
        assert!(name.chars().count() <= 40);
        assert_eq!(worktree.branch, format!("tunafin/{name}"));
    }
}
