//! `muructl completion` (section 13.16, ADR 0106, issue 388): the script
//! a shell reads to complete muructl's commands, subcommands and flags
//! with the tab key.
//!
//! The script for muructl's own commands is generated from the command
//! line definition, so it is never a second description of it. To that
//! is added the part for external commands (section 13.14): their names
//! are asked of muructl when the tab key is pressed, since they come and
//! go without muructl changing, and what follows one is completed by
//! whatever the shell has for `muructl-NAME`, the external command's own
//! completion, since its arguments are its own.

use std::io::Write as _;

use clap::{Args, ValueEnum};

/// What `muructl completion` takes.
#[derive(Args)]
pub struct CompletionArgs {
    /// The shell to print the completion script for.
    #[arg(value_enum, required_unless_present = "external")]
    shell: Option<Shell>,

    /// Print the names of the external commands found, one a line, in
    /// place of a script. The scripts run this to complete them.
    #[arg(long, conflicts_with = "shell")]
    external: bool,
}

/// The shells a script is written for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
}

/// What the bash script adds for external commands. Written for bash
/// 3.2, the one macOS has.
const BASH_EXTERNAL: &str = r#"
# External commands: muructl NAME runs muructl-NAME. Their names are
# completed as first words, and what follows one is completed by the
# completion bash has for muructl-NAME, or as file names.
_muructl_with_external() {
    local cur="${COMP_WORDS[COMP_CWORD]}"
    local external name spec handler rest line
    external="$(muructl completion --external 2>/dev/null)"

    if [[ ${COMP_CWORD} -eq 1 ]]; then
        _muructl "$@"

        while IFS= read -r name; do
            [[ -n "${name}" && "${name}" == "${cur}"* ]] && COMPREPLY+=("${name}")
        done <<< "${external}"

        return 0
    fi

    name="${COMP_WORDS[1]}"

    if ! printf '%s\n' "${external}" | grep -qxF -- "${name}"; then
        _muructl "$@"
        return
    fi

    spec="$(complete -p "muructl-${name}" 2>/dev/null)"

    if [[ -z "${spec}" ]] && declare -F _completion_loader > /dev/null; then
        _completion_loader "muructl-${name}" 2>/dev/null
        spec="$(complete -p "muructl-${name}" 2>/dev/null)"
    fi

    COMPREPLY=()

    if [[ "${spec}" =~ -F[[:space:]]+([^[:space:]]+) ]]; then
        handler="${BASH_REMATCH[1]}"
        rest="${COMP_LINE#*"${COMP_WORDS[0]}"}"
        rest="${rest#*"${name}"}"
        line="muructl-${name}${rest}"
        COMP_POINT=$(( COMP_POINT - ${#COMP_LINE} + ${#line} ))
        COMP_LINE="${line}"
        COMP_WORDS=("muructl-${name}" "${COMP_WORDS[@]:2}")
        COMP_CWORD=$(( COMP_CWORD - 1 ))
        "${handler}" "muructl-${name}" "${cur}" "${COMP_WORDS[COMP_CWORD-1]}"
    fi
}

complete -F _muructl_with_external -o bashdefault -o default muructl
"#;

/// What the zsh script adds for external commands.
const ZSH_EXTERNAL: &str = r#"
# External commands: muructl NAME runs muructl-NAME. Their names are
# completed as first words, and what follows one is completed as zsh
# completes muructl-NAME.
_muructl_with_external() {
    local -a external
    external=(${(f)"$(muructl completion --external 2>/dev/null)"})

    if (( CURRENT == 2 )); then
        local ret=1
        _muructl "$@" && ret=0
        (( $#external )) && compadd -J external-commands -X 'external commands' -a external && ret=0
        return ret
    fi

    if (( ${external[(Ie)$words[2]]} )); then
        words=("muructl-$words[2]" "${(@)words[3,-1]}")
        (( CURRENT-- ))
        _normal
        return
    fi

    _muructl "$@"
}

compdef _muructl_with_external muructl
"#;

/// What the fish script adds for external commands.
const FISH_EXTERNAL: &str = r#"
# External commands: muructl NAME runs muructl-NAME. Their names are
# completed as first words, and what follows one is completed as fish
# completes muructl-NAME.
function __muructl_external_commands
    muructl completion --external 2>/dev/null
end

function __muructl_needs_first_word
    set -l tokens (commandline -opc)
    test (count $tokens) -eq 1
end

function __muructl_in_external
    set -l tokens (commandline -opc)
    test (count $tokens) -ge 2; and contains -- $tokens[2] (__muructl_external_commands)
end

function __muructl_complete_external
    set -l tokens (commandline -opc) (commandline -ct)
    complete -C "muructl-$tokens[2] $tokens[3..-1]"
end

complete -c muructl -n __muructl_needs_first_word -f -a '(__muructl_external_commands)' -d 'External command'
complete -c muructl -n __muructl_in_external -f -a '(__muructl_complete_external)'
"#;

/// The script for a shell: what clap generates from the definition of
/// muructl's own commands, then the part for external commands.
pub fn script(shell: Shell, command: &mut clap::Command) -> String {
    let (generator, external) = match shell {
        Shell::Bash => (clap_complete::Shell::Bash, BASH_EXTERNAL),
        Shell::Zsh => (clap_complete::Shell::Zsh, ZSH_EXTERNAL),
        Shell::Fish => (clap_complete::Shell::Fish, FISH_EXTERNAL),
    };

    let mut generated = Vec::new();
    clap_complete::generate(generator, command, "muructl", &mut generated);

    let mut script = String::from_utf8_lossy(&generated).into_owned();
    script.push_str(external);
    script
}

/// `muructl completion`.
pub fn completion(args: &CompletionArgs, command: &mut clap::Command) -> anyhow::Result<()> {
    let text = match args.shell {
        Some(shell) => script(shell, command),
        None => crate::external::names(command)
            .iter()
            .map(|name| format!("{name}\n"))
            .collect(),
    };

    // A reader that takes only the start of it, as `head` does, ends
    // the command as it ends any that only prints.

    std::io::stdout()
        .lock()
        .write_all(text.as_bytes())
        .inspect_err(muru_common::log::reader_gone)?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory as _, Parser as _};

    use super::*;

    #[test]
    fn each_script_completes_muructls_commands_and_hands_external_ones_on() {
        for (shell, own, external) in [
            (
                Shell::Bash,
                "_muructl() {",
                "complete -F _muructl_with_external -o bashdefault -o default muructl",
            ),
            (
                Shell::Zsh,
                "#compdef muructl",
                "compdef _muructl_with_external muructl",
            ),
            (
                Shell::Fish,
                "complete -c muructl",
                "complete -c muructl -n __muructl_in_external",
            ),
        ] {
            let script = script(shell, &mut crate::Cli::command());

            assert!(script.contains(own), "{shell:?}: no {own}");
            assert!(script.contains(external), "{shell:?}: no {external}");
            assert!(script.contains("muructl completion --external"));

            // muructl's own commands and flags, from the definition.

            for word in ["deploy", "rollback", "completion", "print-config"] {
                assert!(script.contains(word), "{shell:?}: no {word}");
            }
        }
    }

    #[test]
    fn a_shell_or_the_external_names_is_asked_for_and_not_both() {
        let parse = |line: &str| crate::Cli::try_parse_from(line.split_whitespace());

        assert!(parse("muructl completion zsh").is_ok());
        assert!(parse("muructl completion --external").is_ok());
        assert!(parse("muructl completion").is_err());
        assert!(parse("muructl completion zsh --external").is_err());
        assert!(parse("muructl completion powershell").is_err());
    }
}
