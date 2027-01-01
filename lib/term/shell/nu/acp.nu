# ACP agent CLIs for the nushell integration: with TERN_ACP set (Tern's
# executable), those of `claude`, `codex`, `copilot`, `agy`, `vibe`, `opencode`
# and `pi` that are on PATH open as ACP chats through `tern acp`. The terminal
# has nu read this file after tern-integration.nu only while TERN_ACP is set, so
# the commands stand in for ones the user's own files define. A TERN_ACP that no
# longer runs leaves the CLI itself.
#
# nu defines a command whatever the code around it says, unless that code is a
# hook's string: the first prompt's hooks run the definitions of the CLIs found,
# which wait in `$env.__tern.acp`.

$env.__tern.acp = (
	[claude codex copilot agy vibe opencode pi]
	| where {|cli| which $"^($cli)" | is-not-empty }
	| each {|cli|
		'def --wrapped CLI [...args] {
			if (which ($env.TERN_ACP? | default "") | is-not-empty) {
				^$env.TERN_ACP acp --typed=CLI ...$args
			} else {
				^CLI ...$args
			}
		}' | str replace --all CLI $cli
	}
	| str join "\n"
)

if ($env.__tern.acp | is-not-empty) {
	$env.config.hooks.pre_prompt = ($env.config.hooks.pre_prompt? | default [] | append {
		condition: {|| $env.__tern.acp | is-not-empty }
		code: ($env.__tern.acp + "\n$env.__tern.acp = ''")
	})
}
