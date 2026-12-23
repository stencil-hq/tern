//! This user's remote service under OpenRC's user services (0.60 and later;
//! Alpine 3.22 and later): the script `~/.config/rc/init.d/tern-remote`, run
//! by `supervise-daemon` and managed with `rc-service --user` and `rc-update
//! --user`.
//!
//! OpenRC keeps a user's services in a session of their own, started at boot
//! by the system service `user.<name>` or at login by `pam_openrc`. Until one
//! runs, `rc-service --user` refuses to start anything ([`session`]).

use std::{
	fmt::Write as _,
	fs, io,
	path::{Path, PathBuf},
	process::{Command, Stdio},
	sync::LazyLock,
};

use stencil_os::user::{self, Account, Env};

use super::{super::setup, Service};

/// The service's script.
const SCRIPT: &str = include_str!("../../../../dist/tern-remote-user.openrc");
/// The service's name: its script's file name.
const NAME: &str = "tern-remote";
/// What enables and starts the service, for people.
const START: &str =
	"rc-update --user add tern-remote default && rc-service --user tern-remote start";

/// Whether OpenRC runs user services on this machine: systemd did not boot it
/// and `rc-service` takes `--user`. Asked once.
pub(super) fn available() -> bool {
	static AVAILABLE: LazyLock<bool> = LazyLock::new(|| {
		!Path::new("/run/systemd/system").exists()
			&& tool("rc-service")
				.args(["--user", "--help"])
				.status()
				.is_ok_and(|status| status.success())
	});
	*AVAILABLE
}

/// Where OpenRC finds the service's script for the user at `home`:
/// `rc/init.d` in `$XDG_CONFIG_HOME`, else in `~/.config`.
pub(super) fn path(home: &Path) -> PathBuf {
	Env::current()
		.path("XDG_CONFIG_HOME")
		.unwrap_or_else(|| home.join(".config"))
		.join("rc/init.d")
		.join(NAME)
}

/// The script running `service`.
pub(super) fn script(service: &Service<'_>) -> String {
	let env = service
		.env
		.iter()
		.fold(String::new(), |mut out, (key, value)| {
			let _ = writeln!(out, "export {key}={}", setup::quote(value));
			out
		});
	SCRIPT
		.replace("@TERN@", &setup::quote(&service.exe.to_string_lossy()))
		.replace("@STATE@", &setup::quote(&service.state.to_string_lossy()))
		.replace("@ENV@\n", &env)
}

/// The command line a script runs: its `command` and `command_args`, each
/// evaluated as OpenRC does, once when assigned and once when started. A word
/// naming another of the script's variables becomes its value; other
/// expansions, in a script written by hand, stay as they are.
pub(super) fn words(script: &str) -> Vec<String> {
	let value = |name: &str| {
		let assigned = script
			.lines()
			.find_map(|line| line.strip_prefix(name)?.strip_prefix('='))?;
		split(assigned).into_iter().next()
	};
	["command", "command_args"]
		.into_iter()
		.filter_map(value)
		.flat_map(|line| split(&line))
		.map(|word| word.strip_prefix('$').and_then(value).unwrap_or(word))
		.collect()
}

/// The words of a shell command line, its quotes removed and nothing expanded.
fn split(line: &str) -> Vec<String> {
	let mut words = Vec::new();
	let mut word: Option<String> = None;
	let mut quote = None;
	let mut chars = line.chars();
	while let Some(c) = chars.next() {
		match quote {
			Some(q) if q == c => quote = None,
			None if matches!(c, '\'' | '"') => {
				quote = Some(c);
				word.get_or_insert_default();
			},
			None if c.is_whitespace() => words.extend(word.take()),
			None | Some('"') if c == '\\' => word.get_or_insert_default().extend(chars.next()),
			_ => word.get_or_insert_default().push(c),
		}
	}
	words.extend(word);
	words
}

/// `program` (`rc-service`, `rc-update`) without input or output, told this
/// user's runtime directory: a login over `ssh` without PAM has no
/// `$XDG_RUNTIME_DIR`, which `--user` needs.
fn tool(program: &str) -> Command {
	let mut command = Command::new(program);
	command
		.env("XDG_RUNTIME_DIR", user::runtime_dir())
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.stderr(Stdio::null());
	command
}

/// `rc-service --user tern-remote ACTION`, without input or output.
pub(in super::super) fn service(action: &str) -> Command {
	let mut command = tool("rc-service");
	command.args(["--user", NAME, action]);
	command
}

/// `rc-update --user add tern-remote default`, without input or output: the
/// service starts with the user's session. Succeeds when it already does.
pub(super) fn enable() -> Command {
	let mut command = tool("rc-update");
	command.args(["--user", "add", NAME, "default"]);
	command
}

/// Where OpenRC keeps the state of this user's session.
fn state_dir() -> PathBuf {
	user::runtime_dir().join("openrc")
}

/// Whether this user's OpenRC session runs, so services can start in it.
pub(in super::super) fn session() -> bool {
	state_dir().join("softlevel").exists()
}

/// The service's state as OpenRC names it (`None`: it can't say, as without a
/// session or a script). It runs when `started`.
///
/// # Errors
/// `rc-service` could not start.
pub(in super::super) fn state() -> io::Result<Option<&'static str>> {
	Ok(match service("status").status()?.code() {
		Some(0) => Some("started"),
		Some(3) => Some("stopped"),
		Some(4) => Some("stopping"),
		Some(8) => Some("starting"),
		Some(16) => Some("inactive"),
		Some(32) => Some("crashed"),
		Some(64) => Some("unsupervised"),
		_ => None,
	})
}

/// The process `supervise-daemon` runs for the service: Tern's, not its own.
pub(in super::super) fn pid() -> Option<u32> {
	fs::read_to_string(state_dir().join("options").join(NAME).join("child_pid"))
		.ok()?
		.trim()
		.parse()
		.ok()
}

/// The commands, run once as root, that have OpenRC start `account`'s services
/// at boot (`None`: `user.<name>` is set up).
pub(super) fn boot(account: &Account) -> Option<String> {
	let service = format!("user.{}", account.name);
	(!Path::new("/etc/init.d").join(&service).exists()).then(|| {
		format!(
			"# as root; on Alpine first: apk add openrc-user-pam pam-rundir\n  ln -s user \
			 /etc/init.d/{service} && rc-update add {service} default && rc-service {service} start"
		)
	})
}

/// The commands that enable and start `account`'s service.
pub(super) fn start(account: &Account) -> String {
	if Env::current().path("XDG_RUNTIME_DIR").is_some() {
		String::from(START)
	} else {
		format!("export XDG_RUNTIME_DIR=/run/user/{}\n  {START}", account.uid)
	}
}

#[cfg(test)]
mod tests {
	use super::{super::installed_in, *};

	#[test]
	fn a_script_says_what_it_runs_whatever_the_paths() {
		for path in ["/home/me/.config/tern", "/a  b/*/$HOME/\"x\"/it's\\n", "/100%/&;|"] {
			let service = Service {
				manager: super::super::Manager::OpenRc,
				exe:     Path::new(path),
				state:   Path::new(path),
				pass:    true,
				allow:   &[],
				env:     &[],
				user:    None,
			};
			let script = script(&service);
			assert_eq!(words(&script), [path, "remote", "serve", "--user", "--state-dir", path]);
			assert_eq!(installed_in(&script).state_dir, Some(PathBuf::from(path)), "{script}");
		}
	}

	/// A script someone wrote before Tern had one is this user's service too.
	#[test]
	fn a_script_written_by_hand_counts_as_the_user_service() {
		let script = "#!/sbin/openrc-run\nsupervisor=\"supervise-daemon\"\ncommand=\"${HOME}/.local/\
		              bin/tern\"\ncommand_args=\"remote serve --user ${tern_args:-}\"\n";
		let installed = installed_in(script);
		assert!(installed.user);
		assert_eq!(installed.state_dir, None);
	}

	/// `sh` reads the script as [`words`] does: evaluated twice, each path one
	/// word, and the proxy's password in the environment alone.
	#[test]
	fn a_shell_runs_the_script_with_its_paths_and_proxy_intact() {
		let path = "/a  b/*/$HOME/\"x\"/it's";
		let proxy = "http://u:p%20$x'\"@proxy:3128";
		let env = [(String::from("HTTPS_PROXY"), String::from(proxy))];
		let service = Service {
			manager: super::super::Manager::OpenRc,
			exe:     Path::new(path),
			state:   Path::new(path),
			pass:    true,
			allow:   &[],
			env:     &env,
			user:    None,
		};
		let mut script = script(&service);
		script.push_str(
			"eval set -- $command $command_args\nprintf '%s\\n' \"$@\"\nprintenv HTTPS_PROXY\n",
		);
		let output = Command::new("sh")
			.args(["-c", &script])
			.output()
			.expect("sh runs");
		let said = String::from_utf8_lossy(&output.stdout);
		assert_eq!(said.lines().collect::<Vec<_>>(), [
			path,
			"remote",
			"serve",
			"--user",
			"--state-dir",
			path,
			proxy
		]);
		assert!(
			!words(&script)
				.iter()
				.any(|word| word.contains("proxy:3128"))
		);
	}
}
