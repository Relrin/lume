//! A program of a Linux distribution, started as the user's own terminal there would
//! find it.
//!
//! `wsl.exe --exec` starts a program with no shell, and so with none of the user's
//! start-up files: its `PATH` is the one WSL gives every distribution. A program that an
//! installer put in `~/.local/bin`, or anywhere else that `~/.profile` puts on `PATH`, is
//! not found there, though the user's own terminal finds it. So a program is started
//! through the user's login shell, which reads those files, and its words are handed to
//! that shell as arguments: no shell reads them.
//!
//! A terminal's shell is also an interactive one, and reads more: `~/.bashrc`, where
//! nvm, and the like of it, put their programs on `PATH`, past the line that ends the
//! file for any shell that is not interactive. So the `PATH` an interactive login shell
//! ends with is asked for first, as editors that run programs in WSL ask for it, and
//! the program is given that one.

/// What runs a program, its words being the script's own arguments.
///
/// The user's shell is started as a login shell where it is one that takes `-l` and
/// `-c` as `sh` does, and `/bin/sh` is otherwise. What the start-up files write goes to
/// the error output, so that the program's output is its own and may carry a protocol.
/// A start-up file that goes to another folder does not take the program with it.
///
/// Before it, the same shell, interactive this time, says its `PATH`. It is asked with
/// no terminal and no input, so that a start-up file can neither wait for the user nor
/// read what was meant for the program, and for five seconds at most. Where it says
/// nothing, having been stopped or having handed itself to another program, the login
/// shell's own `PATH` stays.
const LOGIN: &str = concat!(
    "case ${SHELL##*/} in bash|zsh|ksh|mksh|dash|ash|sh) s=$SHELL ;; *) s= ;; esac; ",
    "[ -n \"$s\" ] && [ -x \"$s\" ] || s=/bin/sh; ",
    "w=; command -v setsid >/dev/null 2>&1 && w=setsid; ",
    "command -v timeout >/dev/null 2>&1 && w=\"$w timeout -k 1 5\"; ",
    "p=$($w \"$s\" -l -i -c 'printf \"\\n=lume-path=%s=lume-path-end=\\n\" \"$PATH\"' ",
    "</dev/null 2>/dev/null); ",
    "case $p in *=lume-path=*=lume-path-end=*) p=${p##*=lume-path=}; p=${p%%=lume-path-end=*} ;; ",
    "*) p= ;; esac; ",
    "exec \"$s\" -l -c '[ -n \"$1\" ] && PATH=$1 && export PATH; cd -- \"$0\" 2>/dev/null; shift; ",
    "exec \"$@\" 1>&3 3>&-' \"$PWD\" \"$p\" \"$@\" 3>&1 1>&2",
);

/// The words that follow `wsl.exe --exec` to run `command`, a program and its
/// arguments, with what the user's login shell puts in its environment. With no
/// `command`, they are what goes before one.
pub fn login_exec<S: AsRef<str>>(command: &[S]) -> Vec<String> {
    let mut words = vec![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        LOGIN.to_owned(),
        "sh".to_owned(),
    ];
    for word in command {
        words.push(word.as_ref().to_owned());
    }
    words
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    /// Plays a login shell's start-up files with what such files do, then runs a program
    /// that is only on the `PATH` they set, through [`LOGIN`] given as `$1`. What it
    /// prints is how each run ended, what the program wrote, and what was written beside.
    const PLAYED: &str = r#"
t=$(mktemp -d) || exit 1
mkdir "$t/bin" "$t/work"
cat > "$t/sh" <<'EOF'
#!/bin/sh
[ "$1" = -l ] || exit 99
shift
echo "said by a start-up file"
PATH="$FAKE_BIN:$PATH"
export PATH
cd /
exec /bin/sh "$@"
EOF
printf '%s\n' '#!/bin/sh' 'exit 98' > "$t/fish"
printf '%s\n' 'echo "said by .profile"' 'PATH="$FAKE_BIN:$PATH"' 'export PATH' > "$t/.profile"
printf '%s\n' '#!/bin/sh' 'printf "[%s]\n" "$@"' 'pwd' > "$t/bin/agent-here"
chmod +x "$t/sh" "$t/fish" "$t/bin/agent-here"
cd "$t/work" || exit 1
export FAKE_BIN="$t/bin"
for shell in "$t/sh" "$t/fish"; do
  HOME="$t" SHELL="$shell" /bin/sh -c "$1" sh agent-here 'a b' '$HOME' "it's" '' \
    > "$t/out" 2> "$t/err"
  echo "ended $?"
  sed "s|^$t|T|" "$t/out"
  echo "beside: $(grep -c '^said by' "$t/err")"
done
cd / && rm -rf "$t"
"#;

    /// A POSIX `sh` to play it with: this machine's, or on Windows that of the
    /// distribution `LUME_TEST_DISTRO` names. Nothing where there is neither.
    fn posix_sh() -> Option<Command> {
        if cfg!(not(windows)) {
            return Some(Command::new("/bin/sh"));
        }
        let Ok(distro) = std::env::var("LUME_TEST_DISTRO") else {
            eprintln!("LUME_TEST_DISTRO names no distribution: nothing is tested");
            return None;
        };
        let wsl = std::path::PathBuf::from(std::env::var_os("SystemRoot")?)
            .join("System32")
            .join("wsl.exe");
        let mut command = Command::new(wsl);
        command.args(["-d", &distro, "--cd", "/", "--exec", "/bin/sh"]);
        Some(command)
    }

    /// Plays a shell whose interactive start-up file is what decides: one that puts a
    /// folder on `PATH` as nvm does (`nvm`), one that hands the shell to another program
    /// (`gone`), and one that takes too long (`slow`). Each of them also reads all of its
    /// input. A program in that folder and one on the login shell's own `PATH` are run
    /// through [`LOGIN`], given as `$1`, with a line on their input, which they say back.
    const PLAYED_INTERACTIVE: &str = r#"
t=$(mktemp -d) || exit 1
mkdir "$t/bin" "$t/nvm" "$t/work"
cat > "$t/bash" <<'EOF'
#!/bin/sh
[ "$1" = -l ] || exit 99
shift
PATH="$FAKE_BIN:$PATH"
if [ "$1" = -i ]; then
  shift
  echo "said by .bashrc"
  cat > /dev/null
  case $RC in
    nvm) PATH="$FAKE_NVM:$PATH" ;;
    gone) exec true ;;
    slow) sleep 30 ;;
  esac
fi
export PATH
exec /bin/sh "$@"
EOF
printf '%s\n' '#!/bin/sh' 'echo "heard $(cat)"' > "$t/nvm/agent-nvm"
cp "$t/nvm/agent-nvm" "$t/bin/agent-bin"
chmod +x "$t/bash" "$t/nvm/agent-nvm" "$t/bin/agent-bin"
cd "$t/work" || exit 1
export FAKE_BIN="$t/bin" FAKE_NVM="$t/nvm"
for case in "nvm agent-nvm" "nvm agent-bin" "gone agent-nvm" "gone agent-bin" "slow agent-bin"; do
  set -- "$1" $case
  echo "the line" | HOME="$t" SHELL="$t/bash" RC="$2" /bin/sh -c "$1" sh "$3" \
    > "$t/out" 2> "$t/err"
  echo "$2 $3: ended $? $(cat "$t/out")"
done
cd / && rm -rf "$t"
"#;

    #[test]
    fn a_program_is_handed_on_after_a_script_that_never_changes() {
        let words = login_exec(&["claude", "--resume", "a b; rm -rf ~"]);
        assert_eq!(words[..2], ["/bin/sh", "-c"]);
        assert_eq!(words[2], LOGIN);
        assert_eq!(words[3..], ["sh", "claude", "--resume", "a b; rm -rf ~"]);
        assert_eq!(login_exec::<&str>(&[]), words[..4]);
    }

    #[test]
    fn a_program_is_found_on_the_path_the_login_shell_sets_and_is_told_its_words_as_they_are() {
        let Some(mut sh) = posix_sh() else {
            return;
        };
        let ran = sh.args(["-c", PLAYED, "played", LOGIN]).output().unwrap();
        let said = String::from_utf8_lossy(&ran.stdout).replace("\r\n", "\n");
        assert!(
            ran.status.success(),
            "{said}{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        // The user's own shell where it takes `-l` as `sh` does, and `sh` where it is
        // another: each finds the program, in the folder it was started in, with nothing
        // of the start-up files on its output.
        let once = "ended 0\n[a b]\n[$HOME]\n[it's]\n[]\nT/work\nbeside: 1\n";
        assert_eq!(said, once.repeat(2));
    }

    #[test]
    fn a_program_is_found_on_the_path_an_interactive_shell_sets_and_keeps_its_input() {
        let Some(mut sh) = posix_sh() else {
            return;
        };
        let started = std::time::Instant::now();
        let ran = sh
            .args(["-c", PLAYED_INTERACTIVE, "played", LOGIN])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&ran.stdout).replace("\r\n", "\n");
        assert!(
            ran.status.success(),
            "{said}{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        // Found where only the interactive shell looks, with the line meant for it: the
        // start-up file that read its input read none of the program's. A shell that
        // says nothing, or is stopped, leaves the login shell's `PATH`, which still
        // finds what is on it.
        assert_eq!(
            said,
            "nvm agent-nvm: ended 0 heard the line\n\
             nvm agent-bin: ended 0 heard the line\n\
             gone agent-nvm: ended 127 \n\
             gone agent-bin: ended 0 heard the line\n\
             slow agent-bin: ended 0 heard the line\n"
        );
        // The slow one is stopped, and with it what it started.
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }
}
