# Print an optspec for argparse to handle cmd's options that are independent of any subcommand.
function __fish_muster_global_optspecs
    string join \n no-color h/help V/version
end

function __fish_muster_needs_command
    # Figure out if the current invocation already has a command.
    set -l cmd (commandline -opc)
    set -e cmd[1]
    argparse -s (__fish_muster_global_optspecs) -- $cmd 2>/dev/null
    or return
    if set -q argv[1]
        # Also print the command, so this can be used to figure out what it is.
        echo $argv[1]
        return 1
    end
    return 0
end

function __fish_muster_using_subcommand
    set -l cmd (__fish_muster_needs_command)
    test -z "$cmd"
    and return 1
    contains -- $cmd[1] $argv
end

complete -c muster -n "__fish_muster_needs_command" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_needs_command" -s h -l help -d 'Print help (see more with \'--help\')'
complete -c muster -n "__fish_muster_needs_command" -s V -l version -d 'Print version'
complete -c muster -n "__fish_muster_needs_command" -f -a "launch" -d 'Open the configured terminal application running Muster'
complete -c muster -n "__fish_muster_needs_command" -f -a "add" -d 'Capture a task using quick-add syntax'
complete -c muster -n "__fish_muster_needs_command" -f -a "ls" -d 'List tasks matching an optional query'
complete -c muster -n "__fish_muster_needs_command" -f -a "today" -d 'Print today\'s agenda and scheduled tasks'
complete -c muster -n "__fish_muster_needs_command" -f -a "next" -d 'Print the single highest-urgency next task'
complete -c muster -n "__fish_muster_needs_command" -f -a "done" -d 'Mark one or more tasks as done'
complete -c muster -n "__fish_muster_needs_command" -f -a "start" -d 'Start working on a task and begin its timer'
complete -c muster -n "__fish_muster_needs_command" -f -a "stop" -d 'Stop the active task timer'
complete -c muster -n "__fish_muster_needs_command" -f -a "edit" -d 'Edit a task in $EDITOR with front-matter'
complete -c muster -n "__fish_muster_needs_command" -f -a "plan" -d 'Run the deterministic planner (optionally with AI assistance)'
complete -c muster -n "__fish_muster_needs_command" -f -a "summary" -d 'Generate a daily, weekly, or standup summary'
complete -c muster -n "__fish_muster_needs_command" -f -a "cal" -d 'Print calendar agenda'
complete -c muster -n "__fish_muster_needs_command" -f -a "feed" -d 'Print feed headlines'
complete -c muster -n "__fish_muster_needs_command" -f -a "sync" -d 'Force external provider sync or inspect sync health'
complete -c muster -n "__fish_muster_needs_command" -f -a "daemon" -d 'Manage the optional background daemon'
complete -c muster -n "__fish_muster_needs_command" -f -a "auth" -d 'Configure or inspect integration and AI credentials'
complete -c muster -n "__fish_muster_needs_command" -f -a "doctor" -d 'Run read-only environment, config, SQLite, and integration diagnostics'
complete -c muster -n "__fish_muster_needs_command" -f -a "init" -d 'Run first-run onboarding wizard (or headless `--defaults` bootstrap)'
complete -c muster -n "__fish_muster_needs_command" -f -a "completions" -d 'Print or install shell completions for `muster` (and `mr` when available)'
complete -c muster -n "__fish_muster_needs_command" -f -a "help" -d 'Print this message or the help of the given subcommand(s)'
complete -c muster -n "__fish_muster_using_subcommand launch" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand launch" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand add" -l provider -d 'Override AI provider for this call' -r
complete -c muster -n "__fish_muster_using_subcommand add" -l model -d 'Override AI model for this call' -r
complete -c muster -n "__fish_muster_using_subcommand add" -l ai -d 'Use AI fallback for natural-language parsing'
complete -c muster -n "__fish_muster_using_subcommand add" -l preview -d 'Preview parsed fields without saving'
complete -c muster -n "__fish_muster_using_subcommand add" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand add" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand ls" -l json -d 'Output machine-readable JSON'
complete -c muster -n "__fish_muster_using_subcommand ls" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand ls" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand today" -l json -d 'Output machine-readable JSON'
complete -c muster -n "__fish_muster_using_subcommand today" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand today" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand next" -l json -d 'Output machine-readable JSON'
complete -c muster -n "__fish_muster_using_subcommand next" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand next" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand done" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand done" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand start" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand start" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand stop" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand stop" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand edit" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand edit" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand plan" -l day -d 'Target date (YYYY-MM-DD)' -r
complete -c muster -n "__fish_muster_using_subcommand plan" -l week -d 'Plan across the full week'
complete -c muster -n "__fish_muster_using_subcommand plan" -l apply -d 'Apply the generated proposal to the calendar'
complete -c muster -n "__fish_muster_using_subcommand plan" -l json -d 'Output machine-readable JSON'
complete -c muster -n "__fish_muster_using_subcommand plan" -l ai -d 'Enable AI plan re-roll'
complete -c muster -n "__fish_muster_using_subcommand plan" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand plan" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand summary" -l daily -d 'Generate a daily summary'
complete -c muster -n "__fish_muster_using_subcommand summary" -l weekly -d 'Generate a weekly summary'
complete -c muster -n "__fish_muster_using_subcommand summary" -l standup -d 'Generate a standup summary'
complete -c muster -n "__fish_muster_using_subcommand summary" -l json -d 'Output machine-readable JSON'
complete -c muster -n "__fish_muster_using_subcommand summary" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand summary" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand cal" -l week -d 'Show the full week'
complete -c muster -n "__fish_muster_using_subcommand cal" -l json -d 'Output machine-readable JSON'
complete -c muster -n "__fish_muster_using_subcommand cal" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand cal" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand feed" -l json -d 'Output machine-readable JSON'
complete -c muster -n "__fish_muster_using_subcommand feed" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand feed" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand sync" -l full -d 'Perform a full reconciliation'
complete -c muster -n "__fish_muster_using_subcommand sync" -l status -d 'Inspect sync and outbox status'
complete -c muster -n "__fish_muster_using_subcommand sync" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand sync" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand daemon" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand daemon" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand auth" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand auth" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand doctor" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand doctor" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand init" -l defaults -d 'Run headlessly and write safe defaults'
complete -c muster -n "__fish_muster_using_subcommand init" -l no-shell -d 'Skip shell alias and completion setup'
complete -c muster -n "__fish_muster_using_subcommand init" -l force -d 'Overwrite existing config files after backing them up to `*.bak`'
complete -c muster -n "__fish_muster_using_subcommand init" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand init" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand completions" -l install -d 'Install into the shell configuration'
complete -c muster -n "__fish_muster_using_subcommand completions" -l no-color -d 'Disable coloured output (also honours NO_COLOR)'
complete -c muster -n "__fish_muster_using_subcommand completions" -s h -l help -d 'Print help'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "launch" -d 'Open the configured terminal application running Muster'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "add" -d 'Capture a task using quick-add syntax'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "ls" -d 'List tasks matching an optional query'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "today" -d 'Print today\'s agenda and scheduled tasks'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "next" -d 'Print the single highest-urgency next task'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "done" -d 'Mark one or more tasks as done'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "start" -d 'Start working on a task and begin its timer'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "stop" -d 'Stop the active task timer'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "edit" -d 'Edit a task in $EDITOR with front-matter'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "plan" -d 'Run the deterministic planner (optionally with AI assistance)'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "summary" -d 'Generate a daily, weekly, or standup summary'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "cal" -d 'Print calendar agenda'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "feed" -d 'Print feed headlines'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "sync" -d 'Force external provider sync or inspect sync health'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "daemon" -d 'Manage the optional background daemon'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "auth" -d 'Configure or inspect integration and AI credentials'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "doctor" -d 'Run read-only environment, config, SQLite, and integration diagnostics'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "init" -d 'Run first-run onboarding wizard (or headless `--defaults` bootstrap)'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "completions" -d 'Print or install shell completions for `muster` (and `mr` when available)'
complete -c muster -n "__fish_muster_using_subcommand help; and not __fish_seen_subcommand_from launch add ls today next done start stop edit plan summary cal feed sync daemon auth doctor init completions help" -f -a "help" -d 'Print this message or the help of the given subcommand(s)'
