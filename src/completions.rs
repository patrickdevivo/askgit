use anyhow::{Result, bail};
use std::io::Write;

const BASH: &str = r#"_askgit() {
    local cur prev opts subcmds relations shells
    COMPREPLY=()
    cur="${COMP_WORDS[COMP_CWORD]}"
    prev="${COMP_WORDS[COMP_CWORD-1]}"
    opts="-r --repo --repos-dir --rev --all --since --after --until --before --author --first-parent --path --mailmap --renames --json --jsonl --tsv --csv --markdown --md --no-header -x --expanded --timeout -f --file -h --help -V --version"
    subcmds="schema skill version repl completions"
    relations="commits parents trailers changes files refs branches tags status repos tree diff diff_hunks diff_worktree blame read_file grep search_diffs"
    shells="bash zsh fish"

    case "${prev}" in
        -r|--repo|--repos-dir)
            COMPREPLY=( $(compgen -d -- "${cur}") )
            return 0
            ;;
        -f|--file|--path)
            COMPREPLY=( $(compgen -f -- "${cur}") )
            return 0
            ;;
        schema)
            COMPREPLY=( $(compgen -W "${relations}" -- "${cur}") )
            return 0
            ;;
        completions)
            COMPREPLY=( $(compgen -W "${shells}" -- "${cur}") )
            return 0
            ;;
    esac

    if [[ "${cur}" == -* ]]; then
        COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
        return 0
    fi

    COMPREPLY=( $(compgen -W "${subcmds}" -- "${cur}") )
}
complete -F _askgit askgit
"#;

const ZSH: &str = r#"#compdef askgit

_askgit() {
    local -a relations shells
    relations=(
        commits parents trailers changes files refs branches tags status repos
        tree diff diff_hunks diff_worktree blame read_file grep search_diffs
    )
    shells=(bash zsh fish)

    _arguments -s \
        '(-r --repo)'{-r,--repo}'[Local working tree or bare repository (repeatable)]:directory:_files -/' \
        '--repos-dir[Discover immediate Git repositories inside directory]:directory:_files -/' \
        '(--all)--rev[Commit, branch, tag, or two-dot range A..B]:rev:' \
        '(--rev)--all[Walk commits across all local branches and tags]' \
        '--since[Limit commits more recent than date]:date:' \
        '--after[Limit commits more recent than date]:date:' \
        '--until[Limit commits older than date]:date:' \
        '--before[Limit commits older than date]:date:' \
        '--author[Limit commits whose author matches pattern]:pattern:' \
        '--first-parent[Follow only the first parent commit upon seeing a merge]' \
        '*--path[Limit history scans to commits touching pathspec]:path:_files' \
        '--mailmap[Canonicalize author and committer identities using .mailmap]' \
        '--renames[Detect file renames (-M) in changes, diff, and search_diffs]' \
        '(--jsonl --tsv --csv --markdown --md -x --expanded)--json[Emit JSON envelope with column metadata]' \
        '(--json --tsv --csv --markdown --md -x --expanded)--jsonl[Emit one compact JSON object per row]' \
        '(--json --jsonl --csv --markdown --md -x --expanded)--tsv[Emit tab-separated values]' \
        '(--json --jsonl --tsv --markdown --md -x --expanded)--csv[Emit RFC 4180 comma-separated values]' \
        '(--json --jsonl --tsv --csv -x --expanded)'{--markdown,--md}'[Emit GitHub-flavored Markdown pipe table]' \
        '--no-header[Omit header row in TSV and CSV output]' \
        '(--json --jsonl --tsv --csv --markdown --md)'{-x,--expanded}'[Emit vertical record format]' \
        '--timeout[Abort query after N seconds]:seconds:' \
        '(-f --file)'{-f,--file}'[Read SQL query from file or - for stdin]:file:_files' \
        '(-h --help)'{-h,--help}'[Print help]' \
        '(-V --version)'{-V,--version}'[Print version]' \
        '1:command or SQL:(schema skill version repl completions)' \
        '2:argument:->arg2'

    case "$state" in
        arg2)
            case "${words[2]}" in
                schema) _describe -t relations 'relation' relations ;;
                completions) _describe -t shells 'shell' shells ;;
            esac
            ;;
    esac
}

_askgit "$@"
"#;

const FISH: &str = r#"complete -c askgit -f
complete -c askgit -s r -l repo -r -a "(__fish_complete_directories)" -d "Local working tree or bare repository (repeatable)"
complete -c askgit -l repos-dir -r -a "(__fish_complete_directories)" -d "Discover immediate Git repositories inside directory"
complete -c askgit -l rev -r -d "Commit, branch, tag, or two-dot range A..B"
complete -c askgit -l all -d "Walk commits across all local branches and tags"
complete -c askgit -l since -r -d "Limit commits more recent than date"
complete -c askgit -l after -r -d "Limit commits more recent than date"
complete -c askgit -l until -r -d "Limit commits older than date"
complete -c askgit -l before -r -d "Limit commits older than date"
complete -c askgit -l author -r -d "Limit commits whose author matches pattern"
complete -c askgit -l first-parent -d "Follow only the first parent commit upon seeing a merge"
complete -c askgit -l path -r -F -d "Limit history scans to commits touching pathspec"
complete -c askgit -l mailmap -d "Canonicalize author and committer identities using .mailmap"
complete -c askgit -l renames -d "Detect file renames (-M)"
complete -c askgit -l json -d "Emit JSON envelope with column metadata"
complete -c askgit -l jsonl -d "Emit one compact JSON object per row"
complete -c askgit -l tsv -d "Emit tab-separated values"
complete -c askgit -l csv -d "Emit RFC 4180 comma-separated values"
complete -c askgit -l markdown -d "Emit GitHub-flavored Markdown pipe table"
complete -c askgit -l md -d "Emit GitHub-flavored Markdown pipe table"
complete -c askgit -l no-header -d "Omit header row in TSV and CSV output"
complete -c askgit -s x -l expanded -d "Emit vertical record format"
complete -c askgit -l timeout -r -d "Abort query after N seconds"
complete -c askgit -s f -l file -r -F -d "Read SQL query from file or - for stdin"
complete -c askgit -s h -l help -d "Print help"
complete -c askgit -s V -l version -d "Print version"

complete -c askgit -n "not __fish_seen_subcommand_from schema skill version repl completions" -a "schema" -d "Show table and function schema"
complete -c askgit -n "not __fish_seen_subcommand_from schema skill version repl completions" -a "skill" -d "Print built-in LLM/agent usage guide (SKILL.md)"
complete -c askgit -n "not __fish_seen_subcommand_from schema skill version repl completions" -a "version" -d "Show askgit version"
complete -c askgit -n "not __fish_seen_subcommand_from schema skill version repl completions" -a "repl" -d "Start interactive SQL shell"
complete -c askgit -n "not __fish_seen_subcommand_from schema skill version repl completions" -a "completions" -d "Generate shell completion script"

complete -c askgit -n "__fish_seen_subcommand_from schema" -a "commits parents trailers changes files refs branches tags status repos tree diff diff_hunks diff_worktree blame read_file grep search_diffs"
complete -c askgit -n "__fish_seen_subcommand_from completions" -a "bash zsh fish"
"#;

pub fn write(out: &mut impl Write, shell: &str) -> Result<()> {
    let script = match shell {
        "bash" => BASH,
        "zsh" => ZSH,
        "fish" => FISH,
        other => bail!("unsupported shell {other:?} (expected bash, zsh, or fish)"),
    };
    out.write_all(script.as_bytes())?;
    Ok(())
}
