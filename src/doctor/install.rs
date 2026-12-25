use std::env;

use super::report::InstallInfo;

impl InstallInfo {
    /// Describes the running executable, guessing how it was installed from its path.
    #[must_use]
    pub fn detect() -> Self {
        // An unknown path leaves the field empty instead of stopping the diagnosis.
        let executable = env::current_exe()
            .map(|path| return path.display().to_string())
            .unwrap_or_default();
        let method = method(&executable).map(str::to_owned);

        return Self { executable, method };
    }
}

fn method(executable: &str) -> Option<&'static str> {
    let path = executable.replace('\\', "/").to_ascii_lowercase();
    let within = |parts: &[&str]| {
        return parts.iter().any(|part| return path.contains(part));
    };

    let known: [(&str, &[&str]); 11] = [
        (
            "homebrew",
            &["/opt/homebrew/", "/linuxbrew/", "/cellar/", "/homebrew/"],
        ),
        (
            "nix",
            &["/nix/store/", "/.nix-profile/", "/nix/var/nix/profiles/"],
        ),
        ("snap", &["/snap/"]),
        ("flatpak", &["/flatpak/"]),
        ("cargo", &["/.cargo/bin/"]),
        ("uv", &["/.local/share/uv/", "/uv/tools/"]),
        ("pipx", &["/pipx/venvs/"]),
        ("pnpm", &["/pnpm/"]),
        ("bun", &["/.bun/bin/"]),
        ("npm", &["/node_modules/", "/.npm-global/", "/.nvm/"]),
        ("dev", &["/target/debug/", "/target/release/"]),
    ];
    let found = known.iter().find(|(_, parts)| return within(parts));
    if let Some((name, _)) = found {
        return Some(name);
    }

    let system = [
        "/usr/bin/",
        "/usr/local/bin/",
        "/bin/",
        "/sbin/",
        "/usr/sbin/",
    ];
    return system
        .iter()
        .any(|prefix| return path.starts_with(prefix))
        .then_some("system");
}
