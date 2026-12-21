use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A resolved editor command. Arguments may still contain our placeholders.
#[derive(Clone, Debug)]
pub struct ResolvedEditor {
    pub program: String,
    pub args: Vec<String>,
    pub label: String,
    pub has_line_placeholder: bool,
}

impl ResolvedEditor {
    pub fn from_template(template: &str) -> Result<ResolvedEditor, String> {
        let mut parts = split_command_line(template)?;
        if parts.is_empty() {
            return Err("the command is empty".to_string());
        }
        let program = parts.remove(0);
        let label = Path::new(&program)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(&program)
            .to_string();
        let has_line_placeholder = parts.iter().any(|arg| arg.contains("{line}"));
        Ok(ResolvedEditor {
            program,
            args: parts,
            label,
            has_line_placeholder,
        })
    }

    pub fn auto_detect() -> Option<ResolvedEditor> {
        detect_sublime()
            .or_else(detect_vscode)
            .or_else(detect_notepad_plus_plus)
    }

    pub fn open(&self, path: &Path, line: u64, col: u64) -> Result<String, String> {
        let path_text = path.to_string_lossy();
        let line_text = line.to_string();
        let col_text = col.to_string();
        let args: Vec<String> = self
            .args
            .iter()
            .map(|arg| substitute_placeholders(arg, &path_text, &line_text, &col_text))
            .collect();
        spawn_command(&self.program, &args)?;

        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_else(|| path.to_str().unwrap_or("file"));
        Ok(if self.has_line_placeholder {
            format!("Opened {file_name}:{line} in {}", self.label)
        } else {
            format!("Opened {file_name} in {}", self.label)
        })
    }
}

/// Open a file with its Windows file association. This cannot jump to a line.
pub fn open_with_default(path: &Path) -> Result<String, String> {
    let comspec = std::env::var_os("COMSPEC").unwrap_or_else(|| OsString::from("cmd.exe"));
    let mut command = Command::new(comspec);
    command.arg("/D").arg("/C").arg("start").arg("").arg(path);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    command.spawn().map(|_| ()).map_err(|err| {
        format!(
            "Could not open {} with its default Windows action: {err}",
            path.display()
        )
    })?;
    Ok(format!(
        "Opened {} with its default Windows action",
        path.display()
    ))
}

fn spawn_command(program: &str, args: &[String]) -> Result<(), String> {
    let resolved = resolve_program(program).ok_or_else(|| {
        format!("Editor program `{program}` was not found. Set [Editor] Command in RipSaw.ini.")
    })?;
    let is_batch = resolved
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
    let mut command = if is_batch {
        let comspec = std::env::var_os("COMSPEC").unwrap_or_else(|| OsString::from("cmd.exe"));
        let mut command = Command::new(comspec);
        command.arg("/D").arg("/C").arg(&resolved);
        command
    } else {
        Command::new(&resolved)
    };
    command.args(args);
    // Editor commands are frequently console-subsystem launchers (Sublime's
    // `subl.exe` and `.cmd` shims, for example). Spawning one from this GUI
    // process without `CREATE_NO_WINDOW` allocates a console and flashes a DOS
    // box. Hiding the console leaves GUI editors unaffected; it only keeps a
    // wrapper's console window off screen.
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    command
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("Could not start `{}`: {err}", resolved.display()))
}

fn resolve_program(program: &str) -> Option<PathBuf> {
    let path = Path::new(program);
    if path.is_absolute() || program.contains('/') || program.contains('\\') {
        return Some(path.to_path_buf());
    }
    find_in_path(program).or_else(|| path.is_file().then(|| path.to_path_buf()))
}

fn find_in_path(program: &str) -> Option<PathBuf> {
    if program.is_empty() {
        return None;
    }
    let program_path = Path::new(program);
    let mut names = Vec::new();
    if program_path.extension().is_some() {
        names.push(program.to_string());
    } else {
        let pathext =
            std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
        for ext in pathext.split(';').filter(|ext| !ext.is_empty()) {
            names.push(format!("{program}{ext}"));
        }
        names.push(program.to_string());
    }

    let mut directories = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        directories.extend(std::env::split_paths(&path));
    }
    if let Ok(cwd) = std::env::current_dir() {
        directories.insert(0, cwd);
    }

    for directory in directories {
        for name in &names {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn substitute_placeholders(template: &str, path: &str, line: &str, col: &str) -> String {
    // Substitute the path last. If a file name happens to contain text such as
    // "{line}", it must not be treated as another placeholder.
    template
        .replace("{line}", line)
        .replace("{col}", col)
        .replace("{path}", path)
}

fn split_command_line(template: &str) -> Result<Vec<String>, String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut had_token = false;
    for ch in template.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                had_token = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if had_token {
                    parts.push(std::mem::take(&mut current));
                    had_token = false;
                }
            }
            c => {
                current.push(c);
                had_token = true;
            }
        }
    }
    if in_quotes {
        return Err("unterminated quote".to_string());
    }
    if had_token {
        parts.push(current);
    }
    Ok(parts)
}

fn detect_sublime() -> Option<ResolvedEditor> {
    let mut directories = Vec::new();
    if let Some(root) = env_path("ProgramFiles") {
        directories.push(root.join("Sublime Text"));
    }
    if let Some(root) = env_path("ProgramFiles(x86)") {
        directories.push(root.join("Sublime Text"));
    }
    if let Some(root) = env_path("LOCALAPPDATA") {
        directories.push(root.join("Programs").join("Sublime Text"));
    }
    for directory in directories {
        for name in ["subl.exe", "sublime_text.exe"] {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(make_editor(
                    "Sublime Text",
                    candidate,
                    &["{path}:{line}:{col}"],
                ));
            }
        }
    }
    for name in ["subl.exe", "subl", "sublime_text.exe"] {
        if let Some(candidate) = find_in_path(name) {
            return Some(make_editor(
                "Sublime Text",
                candidate,
                &["{path}:{line}:{col}"],
            ));
        }
    }
    None
}

fn detect_vscode() -> Option<ResolvedEditor> {
    let mut candidates = Vec::new();
    if let Some(root) = env_path("LOCALAPPDATA") {
        candidates.push(
            root.join("Programs")
                .join("Microsoft VS Code")
                .join("Code.exe"),
        );
    }
    if let Some(root) = env_path("ProgramFiles") {
        candidates.push(root.join("Microsoft VS Code").join("Code.exe"));
    }
    if let Some(root) = env_path("ProgramFiles(x86)") {
        candidates.push(root.join("Microsoft VS Code").join("Code.exe"));
    }
    for candidate in candidates {
        if candidate.is_file() {
            return Some(make_editor(
                "VS Code",
                candidate,
                &["-g", "{path}:{line}:{col}"],
            ));
        }
    }
    for name in ["code.exe", "code.cmd"] {
        if let Some(candidate) = find_in_path(name) {
            return Some(make_editor(
                "VS Code",
                candidate,
                &["-g", "{path}:{line}:{col}"],
            ));
        }
    }
    None
}

fn detect_notepad_plus_plus() -> Option<ResolvedEditor> {
    let mut candidates = Vec::new();
    if let Some(root) = env_path("ProgramFiles") {
        candidates.push(root.join("Notepad++").join("notepad++.exe"));
    }
    if let Some(root) = env_path("ProgramFiles(x86)") {
        candidates.push(root.join("Notepad++").join("notepad++.exe"));
    }
    for candidate in candidates {
        if candidate.is_file() {
            return Some(make_editor("Notepad++", candidate, &["-n{line}", "{path}"]));
        }
    }
    if let Some(candidate) = find_in_path("notepad++.exe") {
        return Some(make_editor("Notepad++", candidate, &["-n{line}", "{path}"]));
    }
    None
}

fn make_editor(label: &str, program: PathBuf, args: &[&str]) -> ResolvedEditor {
    ResolvedEditor {
        program: program.to_string_lossy().into_owned(),
        args: args.iter().map(|arg| (*arg).to_string()).collect(),
        label: label.to_string(),
        has_line_placeholder: args.iter().any(|arg| arg.contains("{line}")),
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_program_and_arguments() {
        let editor = ResolvedEditor::from_template(
            r#""C:\Program Files\Microsoft VS Code\Code.exe" -g "{path}:{line}:{col}""#,
        )
        .unwrap();
        assert_eq!(
            editor.program,
            r"C:\Program Files\Microsoft VS Code\Code.exe"
        );
        assert_eq!(editor.args, vec!["-g", "{path}:{line}:{col}"]);
        assert!(editor.has_line_placeholder);
    }

    #[test]
    fn rejects_unterminated_quote() {
        assert!(ResolvedEditor::from_template(r#"code "{path}"#).is_err());
    }

    #[test]
    fn substitutes_placeholders_without_reprocessing_path() {
        let result = substitute_placeholders(
            "{path}:{line}:{col}",
            r"C:\folder\{line}-file.rs",
            "42",
            "7",
        );
        assert_eq!(result, r"C:\folder\{line}-file.rs:42:7");
    }

    #[cfg(windows)]
    #[test]
    fn launches_a_cmd_editor_template_with_the_resolved_arguments() {
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("record.cmd");
        let recorded = dir.path().join("args.txt");
        std::fs::write(
            &script,
            "@echo off\r\n\
             >\"%~dp0args.txt\" (\r\n\
             echo %~1\r\n\
             echo %~2\r\n\
             echo %~3\r\n\
             )\r\n",
        )
        .unwrap();

        let template = format!(
            "\"{}\" \"{{path}}\" \"{{line}}\" \"{{col}}\"",
            script.display()
        );
        let editor = ResolvedEditor::from_template(&template).unwrap();
        let file = dir.path().join("file with space.rs");
        let message = editor.open(&file, 42, 7).unwrap();
        assert!(message.contains("42"));

        let mut last_seen = String::new();
        let mut lines: Vec<String> = Vec::new();
        for _ in 0..100 {
            if let Ok(text) = std::fs::read_to_string(&recorded) {
                last_seen = text;
                let current: Vec<&str> = last_seen.lines().collect();
                if current.len() >= 3 {
                    lines = current.into_iter().map(str::to_owned).collect();
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            lines,
            vec![
                file.display().to_string(),
                "42".to_string(),
                "7".to_string()
            ],
            "recorded command arguments; raw file: {last_seen:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn console_editor_launchers_do_not_open_a_console_window() {
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("console-window.ps1");
        let recorded = dir.path().join("console-window.txt");
        std::fs::write(
            &script,
            "param([string]$OutPath)\r\n\
             $sig = '[DllImport(\"kernel32.dll\")] public static extern System.IntPtr GetConsoleWindow();'\r\n\
             Add-Type -MemberDefinition $sig -Name ConsoleWindow -Namespace RipSawTest | Out-Null\r\n\
             [RipSawTest.ConsoleWindow]::GetConsoleWindow().ToInt64() | Set-Content -LiteralPath $OutPath -Encoding ascii\r\n",
        )
        .unwrap();

        let template = format!(
            "powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"{}\" \"{}\"",
            script.display(),
            recorded.display()
        );
        let editor = ResolvedEditor::from_template(&template).unwrap();
        let file = dir.path().join("file.txt");
        std::fs::write(&file, "content").unwrap();
        editor.open(&file, 1, 1).unwrap();

        let mut last_seen = String::new();
        for _ in 0..240 {
            if let Ok(text) = std::fs::read_to_string(&recorded) {
                last_seen = text;
                if !last_seen.trim().is_empty() {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            last_seen.trim(),
            "0",
            "a console-subsystem editor launcher must not get a console window: {last_seen:?}"
        );
    }
}
