// What one render of the activity says: what the content state's sealed text
// says when it opens, and the fallback sentence when it does not.
//
// Needs shared/ActivityState.swift and shared/ActivityText.swift.
import Foundation

/// The words and numbers every presentation of the activity draws from.
///
/// A text that opens is the host's, and everything shown is the text's: the
/// phase, the counts, the timer's start, when the host was last seen, the
/// approval. The clear members beside the seal, which the push gateway could
/// have changed, are read only when the text does not open, and then for
/// the fallback sentence alone: no timer, no "last seen", no buttons.
struct ActivityScene {
	/// The grant of the host shown; the answer buttons name it.
	let grant: String
	/// Whether the sealed text opened.
	let isOpen: Bool
	/// What the host's most urgent agent is doing.
	let phase: TernActivityPhase
	/// Whether the stale date passed without news from the host.
	let isStale: Bool
	/// The name the phone knows the host by: the key store's label for the
	/// grant, whatever the text calls the host. Nil when the text did not
	/// open or the label is empty.
	let host: String?
	/// The agent and what it works on; nil when the text did not open or
	/// names none.
	let label: String?
	/// What the agent is doing or asking; without one, the phase in a few
	/// words, and when the text did not open, the fallback sentence.
	let message: String
	/// Optional session title or headline from v2 text.
	let title: String?
	/// Per-agent live status rows from v2 text.
	let agents: [TernActivityText.Agent]
	/// Finished-turn receipt metrics from v2 text.
	let done: TernActivityText.Done?
	/// The prompt carried by the text for display even when display-only or
	/// expired; interactive buttons read ``ask`` instead.
	let prompt: TernActivityText.Ask?
	/// The approval or question the buttons answer; nil unless the text
	/// opened, says an agent waits and carries a prompt with an `id` whose
	/// time has not passed.
	let ask: TernActivityText.Ask?
	/// How many agents are working and how many wait.
	let working, waiting: Int
	/// When the phase began: the timer's start. Nil when the text did not
	/// open.
	let since: Date?
	/// When the host produced this state, if the text opened and says.
	let lastSeen: Date?

	/// The scene of `state` for the host paired under `grant`, as of `now`,
	/// its text opened with what the key store holds for the grant, if
	/// anything.
	init(state: TernActivityState, grant: String, isStale: Bool, key: PushKey?, now: Date = Date()) {
		self.grant = grant
		self.isStale = isStale
		let text = key.flatMap { TernActivityText.open(sealed: state.sealed, grant: grant, key: $0.key) }
		isOpen = text != nil
		if let text {
			phase = text.phase
			working = max(text.working, 0)
			waiting = max(text.waiting, 0)
			since = Date(timeIntervalSince1970: text.since)
			lastSeen = text.at.map(Date.init(timeIntervalSince1970:))
			host = key.flatMap { $0.host.isEmpty ? nil : $0.host }
			label = text.label.isEmpty ? nil : text.label
			message = text.message.isEmpty ? Self.plain(text.phase) : text.message
			title = text.title.flatMap { $0.isEmpty ? nil : $0 }
			agents = text.agents
			done = text.done
			prompt = text.ask
			ask = text.answerable(at: now)
		} else {
			phase = state.phase
			working = max(state.working, 0)
			waiting = max(state.waiting, 0)
			since = nil
			lastSeen = nil
			host = nil
			label = nil
			message = Self.fallback(state.phase, working: working, waiting: waiting)
			title = nil
			agents = []
			done = nil
			prompt = nil
			ask = nil
		}
	}

	/// The sentence that stands for a text that did not open.
	private static func fallback(_ phase: TernActivityPhase, working: Int, waiting: Int) -> String {
		switch phase {
		case .waiting where waiting > 1: "\(waiting) agents need you"
		case .working where working > 1: "\(working) agents working"
		default: phase.fallback
		}
	}

	/// The phase in a few words, for an agent that sent no message.
	private static func plain(_ phase: TernActivityPhase) -> String {
		switch phase {
		case .working: "Working"
		case .waiting: "Waiting for you"
		case .finished: "Finished"
		case .failed: "Stopped with an error"
		}
	}

	/// The phase as a short status: the count of agents in it, or how the
	/// last one ended.
	var status: String {
		switch phase {
		case .working: "\(max(working, 1)) working"
		case .waiting: "\(max(waiting, 1)) waiting"
		case .finished: "Finished"
		case .failed: "Failed"
		}
	}

	/// The agents still working behind a more urgent phase.
	var alsoWorking: String? {
		isOpen && phase != .working && phase != .finished && working > 0 ? "\(working) working" : nil
	}

	/// The timer's start while elapsed time is worth showing: an agent is
	/// under way or waits, and the host is heard from.
	var timer: Date? {
		isStale || (phase != .working && phase != .waiting) ? nil : since
	}

	/// The lead agent, when per-agent telemetry is present.
	var lead: TernActivityText.Agent? {
		agents.first
	}

	/// The primary headline shown for the current phase.
	var headline: String {
		guard isOpen else {
			return message
		}
		switch phase {
		case .waiting:
			if let promptText = prompt?.text, !promptText.isEmpty {
				return promptText
			}
			return message
		case .working, .finished:
			if let title, !title.isEmpty {
				return title
			}
			return message
		case .failed:
			return message
		}
	}

	/// Compact trailing label for the Dynamic Island while waiting.
	var questionShort: String {
		if let short = prompt?.short, !short.isEmpty {
			return short
		}
		return ask != nil ? "Allow?" : "Waiting"
	}

	/// Optional subtitle or context beneath a waiting question.
	var questionDetail: String? {
		prompt?.detail.flatMap { $0.isEmpty ? nil : $0 }
	}

	/// The question's detail to draw: once the host went quiet, only for as long
	/// as the buttons still answer the question.
	var shownDetail: String? {
		isStale && ask == nil ? nil : questionDetail
	}

	/// Total active subagents across all reported agents.
	var totalSubagents: Int {
		agents.reduce(0) { $0 + max($1.subs, 0) }
	}

	/// Total live tokens across all reported agents.
	var totalTokens: UInt64 {
		agents.reduce(0) { $0 &+ ($1.tokens ?? 0) }
	}

	/// Mean progress `0.0...1.0` across working agents that report progress.
	var leadProgress: Double? {
		let values = agents.filter { $0.phase == .working }.compactMap(\.progress)
		guard !values.isEmpty else {
			return nil
		}
		let sum = values.reduce(0) { $0 + min(max($1, 0), 100) }
		return Double(sum) / Double(values.count * 100)
	}

	/// Compact token count formatting (`950`, `21k`, `182k`, `1.2M`).
	static func formatTokens(_ n: UInt64) -> String {
		if n < 1_000 {
			return "\(n)"
		}
		if n < 1_000_000 {
			let k = (n + 500) / 1_000
			if k >= 1_000 {
				return "1M"
			}
			return "\(k)k"
		}
		let tenths = (n + 50_000) / 100_000
		if tenths >= 100 {
			let whole = (n + 500_000) / 1_000_000
			return "\(whole)M"
		}
		let whole = tenths / 10
		let frac = tenths % 10
		return frac == 0 ? "\(whole)M" : "\(whole).\(frac)M"
	}

	/// Compact duration formatting (`42s`, `14m 03s`, `1h 02m`).
	static func formatDuration(_ seconds: UInt32) -> String {
		if seconds < 60 {
			return "\(seconds)s"
		}
		if seconds < 3_600 {
			let m = seconds / 60
			let s = seconds % 60
			return "\(m)m \(s < 10 ? "0" : "")\(s)s"
		}
		let h = seconds / 3_600
		let m = (seconds % 3_600) / 60
		return "\(h)h \(m < 10 ? "0" : "")\(m)m"
	}

	/// USD cost formatting from cents (`$0.84`, `$12.50`).
	static func formatCost(cents: UInt32) -> String {
		let dollars = cents / 100
		let rem = cents % 100
		return "$\(dollars).\(rem < 10 ? "0" : "")\(rem)"
	}

	/// Everything a presentation shows, as one sentence for VoiceOver.
	var spoken: String {
		var parts = ["Tern"]
		if let host {
			parts.append(host)
		}
		if let label {
			parts.append(label)
		}
		parts.append(headline)
		if phase == .waiting, let shownDetail {
			parts.append(shownDetail)
		}
		if isOpen {
			let models = agents.compactMap { $0.model.isEmpty ? nil : $0.model }
			if !models.isEmpty {
				parts.append(models.joined(separator: ", "))
			}
			parts.append(status)
			if phase == .finished, let done, done.hasMetrics {
				var metrics: [String] = []
				if done.added > 0 || done.removed > 0 {
					metrics.append("+\(done.added) -\(done.removed)")
				}
				if done.files > 0 {
					metrics.append("\(done.files) \(done.files == 1 ? "file" : "files")")
				}
				if done.durationS > 0 {
					metrics.append(Self.formatDuration(done.durationS))
				}
				if done.tokens > 0 {
					metrics.append("\(Self.formatTokens(done.tokens)) tokens")
				}
				if done.cents > 0 {
					metrics.append(Self.formatCost(cents: done.cents))
				}
				if !metrics.isEmpty {
					parts.append(metrics.joined(separator: ", "))
				}
			}
		}
		if let alsoWorking {
			parts.append(alsoWorking)
		}
		if isStale {
			parts.append("not responding")
		}
		return parts.joined(separator: ", ")
	}
}
