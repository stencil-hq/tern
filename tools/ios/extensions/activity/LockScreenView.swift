// The activity on the Lock Screen, and as a banner on devices without a
// Dynamic Island.
import SwiftUI
import WidgetKit

/// Live Activity presentation on the Lock Screen and banner. Each phase uses a
/// focused layout designed to stay within Apple's 160 pt height budget.
@available(iOS 17.2, *)
struct LockScreenView: View {
	/// What to show.
	let scene: ActivityScene

	@Environment(\.colorScheme) private var scheme

	var body: some View {
		let palette = TernPalette(scheme)
		Group {
			switch scene.phase {
			case .waiting:
				if isRichWaiting {
					richWaitingBody(palette)
				} else {
					legacyBody(palette)
				}
			case .working:
				if scene.isOpen, !scene.agents.isEmpty {
					richWorkingBody(palette)
				} else {
					legacyBody(palette)
				}
			case .finished:
				if scene.isOpen, scene.done?.hasMetrics == true || !scene.agents.isEmpty || scene.title != nil {
					richFinishedBody(palette)
				} else {
					legacyBody(palette)
				}
			case .failed:
				failedBody(palette)
			}
		}
		.opacity(scene.isStale ? 0.7 : 1)
		.padding(.horizontal, 16)
		.padding(.vertical, verticalPadding)
		.dynamicTypeSize(...maxDynamicTypeSize)
	}

	private var isRichWaiting: Bool {
		scene.isOpen && (scene.lead != nil || scene.questionDetail != nil || scene.prompt?.text?.isEmpty == false)
	}

	private var verticalPadding: CGFloat {
		if scene.phase == .waiting, isRichWaiting {
			return 12
		}
		if scene.phase == .working, scene.isOpen, scene.agents.count >= 2 {
			return 12
		}
		return 14
	}

	private var maxDynamicTypeSize: DynamicTypeSize {
		if scene.ask != nil || (scene.phase == .working && scene.agents.count >= 2) {
			return .xLarge
		}
		return .xxxLarge
	}

	// MARK: - Waiting (v2)

	private func richWaitingBody(_ palette: TernPalette) -> some View {
		VStack(alignment: .leading, spacing: 0) {
			WhoRow(scene: scene, note: scene.isStale ? nil : scene.alsoWorking) {
				if let lead = scene.lead {
					AgentAvatar(agent: lead, palette: palette, size: 22, stale: scene.isStale)
				} else {
					TernMark()
						.fill(scene.isStale ? AnyShapeStyle(.secondary) : AnyShapeStyle(palette.ink(.waiting)))
						.frame(width: 22, height: 16)
				}
			} tail: {
				if scene.isStale {
					LastSeen(date: scene.lastSeen)
						.font(.caption)
						.foregroundStyle(.secondary)
						.fixedSize()
				} else {
					StatusChip(
						text: scene.waiting > 1 ? "\(scene.waiting) waiting" : "Needs you",
						phase: .waiting, palette: palette)
				}
			}
			.accessibilityElement(children: .ignore)
			.accessibilityLabel(scene.spoken)

			Text(scene.headline)
				.font(.callout.weight(.semibold))
				.foregroundStyle(.primary)
				.lineLimit(2)
				.frame(maxWidth: .infinity, alignment: .leading)
				.transition(.push(from: .bottom))
				.padding(.top, 5)
				.accessibilityHidden(true)

			if !scene.isStale || scene.shownDetail != nil {
				waitingContextRow(palette)
					.padding(.top, 3)
					.accessibilityHidden(true)
			}

			if let ask = scene.ask {
				AnswerButtons(grant: scene.grant, ask: ask, palette: palette, height: 38)
					.padding(.top, 8)
			}
		}
	}

	@ViewBuilder
	private func waitingContextRow(_ palette: TernPalette) -> some View {
		let model = scene.lead.flatMap { $0.model.isEmpty ? nil : $0.model }
		if let detail = scene.shownDetail {
			HStack(spacing: 6) {
				Text(detail)
					.font(.caption)
					.foregroundStyle(.secondary)
					.lineLimit(1)
					.truncationMode(.tail)
				Spacer(minLength: 6)
				if let since = scene.timer {
					Elapsed(since: since)
						.font(.caption.weight(.medium))
						.foregroundStyle(palette.ink(.waiting))
				}
			}
		} else if model != nil || scene.timer != nil || scene.alsoWorking != nil {
			HStack(spacing: 4) {
				if let model {
					Text(model)
						.fontWeight(.medium)
				}
				if let since = scene.timer {
					if model != nil {
						Text("asked")
					} else {
						Text("Asked")
					}
					Elapsed(since: since)
						.foregroundStyle(palette.ink(.waiting))
				} else if let also = scene.alsoWorking {
					if model != nil {
						Text("·")
					}
					Text(also)
				}
				Spacer(minLength: 0)
			}
			.font(.caption)
			.foregroundStyle(.secondary)
			.lineLimit(1)
		}
	}

	// MARK: - Working (v2)

	private func richWorkingBody(_ palette: TernPalette) -> some View {
		VStack(alignment: .leading, spacing: 0) {
			HStack(spacing: 8) {
				if scene.agents.count > 1 {
					AvatarStack(agents: scene.agents, palette: palette, size: 22, limit: 3, stale: scene.isStale)
				} else if let lead = scene.lead {
					AgentAvatar(
						agent: lead, palette: palette, size: 22, stale: scene.isStale, showSubs: lead.subs > 0)
				}
				ViewThatFits(in: .horizontal) {
					ForEach(workingHeaderCandidates, id: \.self) { candidate in
						Text(candidate)
							.font(.footnote.weight(.semibold))
							.foregroundStyle(.secondary)
							.lineLimit(1)
							.fixedSize()
					}
					Text(workingHeaderCandidates.last ?? "Tern")
						.font(.footnote.weight(.semibold))
						.foregroundStyle(.secondary)
						.lineLimit(1)
						.truncationMode(.tail)
				}
				Spacer(minLength: 6)
				if scene.isStale {
					LastSeen(date: scene.lastSeen)
						.font(.caption)
						.foregroundStyle(.secondary)
						.fixedSize()
				} else if let since = scene.timer {
					Elapsed(since: since)
						.font((Elapsed.showsHours(since: since) ? Font.title3 : .title2).weight(.medium))
						.foregroundStyle(palette.ink(.working))
				}
			}
			.accessibilityElement(children: .ignore)
			.accessibilityLabel(scene.spoken)

			Text(scene.headline)
				.font(.subheadline.weight(.semibold))
				.foregroundStyle(.primary)
				.lineLimit(1)
				.truncationMode(.tail)
				.padding(.top, 5)
				.accessibilityHidden(true)

			if scene.agents.count >= 2 {
				VStack(spacing: 4) {
					ForEach(Array(scene.agents.prefix(3).enumerated()), id: \.offset) { _, agent in
						AgentLane(agent: agent, palette: palette)
					}
				}
				.padding(.top, 7)
				.accessibilityHidden(true)
			} else if let only = scene.lead {
				singleWorkingDetail(only, palette: palette)
					.accessibilityHidden(true)
			}
		}
	}

	private var workingHeaderCandidates: [String] {
		if scene.agents.count >= 2 {
			let agents = "\(scene.agents.count) agents"
			let subs = scene.totalSubagents
			var out: [String] = []
			if let host = scene.host {
				if subs > 0 {
					out.append("\(host) · \(agents) · +\(subs) subs")
					out.append("\(host) · \(agents) +\(subs)")
				}
				out.append("\(host) · \(agents)")
			}
			if subs > 0 {
				out.append("\(agents) · +\(subs) subs")
				out.append("\(agents) +\(subs)")
			}
			out.append(agents)
			return out
		}
		if let label = scene.label, let host = scene.host {
			return ["\(label) on \(host)", label]
		}
		return [scene.label ?? scene.host ?? "Tern"]
	}

	@ViewBuilder
	private func singleWorkingDetail(_ agent: TernActivityText.Agent, palette: TernPalette) -> some View {
		if !agent.step.isEmpty {
			Text(agent.step)
				.font(.caption)
				.foregroundStyle(.secondary)
				.lineLimit(1)
				.truncationMode(.tail)
				.padding(.top, 3)
		}
		if agent.progress != nil {
			SegmentedProgressBar(agents: [agent], palette: palette, height: 5)
				.padding(.top, 6)
		}
		let hasMeta = !agent.model.isEmpty || agent.subs > 0 || agent.tokens != nil
		if hasMeta {
			HStack(spacing: 6) {
				if !agent.model.isEmpty {
					Text(agent.model)
						.fontWeight(.medium)
				}
				if agent.subs > 0 {
					Text("+\(agent.subs) \(agent.subs == 1 ? "subagent" : "subagents")")
				}
				Spacer(minLength: 4)
				if let tokens = agent.tokens {
					Text("\(ActivityScene.formatTokens(tokens)) tok")
						.monospacedDigit()
						.contentTransition(.numericText())
				}
			}
			.font(.caption2)
			.foregroundStyle(.secondary)
			.lineLimit(1)
			.padding(.top, 6)
		}
	}

	// MARK: - Finished (v2)

	private func richFinishedBody(_ palette: TernPalette) -> some View {
		VStack(alignment: .leading, spacing: 0) {
			HStack(alignment: .top, spacing: 8) {
				if let lead = scene.lead {
					AgentAvatar(agent: lead, palette: palette, size: 22, stale: scene.isStale)
				} else {
					Image(systemName: "checkmark.circle.fill")
						.font(.system(size: 20))
						.foregroundStyle(scene.isStale ? .secondary : palette.tone(.finished))
				}
				Text(scene.headline)
					.font(.callout.weight(.semibold))
					.foregroundStyle(.primary)
					.lineLimit(2)
					.frame(maxWidth: .infinity, alignment: .leading)
				if scene.isStale {
					LastSeen(date: scene.lastSeen)
						.font(.caption)
						.foregroundStyle(.secondary)
						.fixedSize()
				} else {
					StatusChip(text: "Done", phase: .finished, palette: palette)
				}
			}
			.accessibilityElement(children: .ignore)
			.accessibilityLabel(scene.spoken)

			if let subline = finishedSubline {
				Text(subline)
					.font(.caption)
					.foregroundStyle(.secondary)
					.lineLimit(1)
					.truncationMode(.tail)
					.padding(.top, 4)
					.accessibilityHidden(true)
			}

			if let done = scene.done, done.hasMetrics {
				ReceiptRow(done: done, palette: palette)
					.padding(.top, 8)
					.accessibilityHidden(true)
			}
		}
	}

	private var finishedSubline: String? {
		var parts: [String] = []
		if let label = scene.label, let host = scene.host {
			parts.append("\(label) on \(host)")
		} else if let who = scene.label ?? scene.host {
			parts.append(who)
		}
		if let model = scene.lead?.model, !model.isEmpty {
			parts.append(model)
		}
		if scene.totalSubagents > 0 {
			parts.append("+\(scene.totalSubagents) \(scene.totalSubagents == 1 ? "subagent" : "subagents")")
		}
		return parts.isEmpty ? nil : parts.joined(separator: " · ")
	}

	// MARK: - Failed

	private func failedBody(_ palette: TernPalette) -> some View {
		VStack(alignment: .leading, spacing: 0) {
			WhoRow(scene: scene, note: scene.isStale ? nil : scene.alsoWorking) {
				if scene.isOpen, let lead = scene.lead {
					AgentAvatar(agent: lead, palette: palette, size: 22, stale: scene.isStale)
				} else {
					TernMark()
						.fill(scene.isStale ? AnyShapeStyle(.secondary) : AnyShapeStyle(palette.ink(.failed)))
						.frame(width: 22, height: 16)
				}
			} tail: {
				if scene.isStale {
					LastSeen(date: scene.lastSeen)
						.font(.caption)
						.foregroundStyle(.secondary)
						.fixedSize()
				} else if scene.isOpen {
					StatusChip(text: "Failed", phase: .failed, palette: palette)
				}
			}
			.accessibilityElement(children: .ignore)
			.accessibilityLabel(scene.spoken)

			MessageText(scene: scene)
				.padding(.top, 6)
				.accessibilityHidden(true)
		}
	}

	// MARK: - Legacy v1 / Unopened

	private func legacyBody(_ palette: TernPalette) -> some View {
		VStack(alignment: .leading, spacing: 0) {
			legacyHeader(palette)
				.accessibilityElement(children: .ignore)
				.accessibilityLabel(scene.spoken)
			HStack(alignment: .center, spacing: 12) {
				MessageText(scene: scene)
				if let since = scene.timer {
					Elapsed(since: since)
						.font((Elapsed.showsHours(since: since) ? Font.title3 : .title2).weight(.medium))
						.foregroundStyle(palette.ink(scene.phase))
				}
			}
			.padding(.top, 6)
			.accessibilityHidden(true)
			if let ask = scene.ask {
				AnswerButtons(grant: scene.grant, ask: ask, palette: palette)
					.padding(.top, 10)
			}
		}
	}

	private func legacyHeader(_ palette: TernPalette) -> some View {
		WhoRow(scene: scene, note: scene.isStale ? nil : scene.alsoWorking) {
			TernMark()
				.fill(scene.isStale ? AnyShapeStyle(.secondary) : AnyShapeStyle(palette.ink(scene.phase)))
				.frame(width: 22, height: 16)
		} tail: {
			if scene.isStale {
				LastSeen(date: scene.lastSeen)
					.font(.caption)
					.foregroundStyle(.secondary)
					.fixedSize()
			} else if scene.isOpen {
				StatusChip(text: scene.status, phase: scene.phase, palette: palette)
			}
		}
	}
}
