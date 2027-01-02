// The activity in the Dynamic Island: compact, minimal and expanded. The
// island is black in either appearance, so these take the dark palette.
import SwiftUI
import WidgetKit

/// Compact leading Dynamic Island view: bare crisp vendor glyphs when v2
/// agents are present, otherwise Tern's mark in the phase's colour.
struct IslandCompactLeading: View {
	/// What to show.
	let scene: ActivityScene

	var body: some View {
		let palette = TernPalette(.dark)
		Group {
			if scene.isOpen, !scene.agents.isEmpty, !scene.isStale {
				HStack(spacing: 4) {
					ForEach(Array(scene.agents.prefix(2).enumerated()), id: \.offset) { _, agent in
						AgentGlyph(vendor: agent.vendor, app: agent.app, phase: agent.phase, palette: palette)
							.frame(width: 14, height: 14)
					}
				}
				.padding(.leading, 2)
			} else {
				TernMark()
					.fill(scene.isStale ? Color.gray : palette.tone(scene.phase))
					.frame(width: 22, height: 16)
			}
		}
		.accessibilityElement(children: .ignore)
		.accessibilityLabel(scene.spoken)
	}
}

/// Minimal Dynamic Island view: circular progress ring around the lead
/// vendor glyph when v2 telemetry is present, otherwise Tern's mark.
struct IslandMinimal: View {
	/// What to show.
	let scene: ActivityScene

	var body: some View {
		let palette = TernPalette(.dark)
		Group {
			if scene.isOpen, let lead = scene.lead, !scene.isStale {
				let ring = palette.tone(scene.phase)
				ZStack {
					Circle().stroke(palette.track, lineWidth: 2)
					if let progress = scene.leadProgress {
						Circle()
							.trim(from: 0, to: max(0.08, progress))
							.stroke(ring, style: StrokeStyle(lineWidth: 2, lineCap: .round))
							.rotationEffect(.degrees(-90))
					} else {
						Circle().stroke(ring, lineWidth: 1.75)
					}
					AgentGlyph(vendor: lead.vendor, app: lead.app, phase: lead.phase, palette: palette)
						.frame(width: 11, height: 11)
				}
				.frame(width: 20, height: 20)
			} else {
				TernMark()
					.fill(scene.isStale ? Color.gray : palette.tone(scene.phase))
					.frame(width: 20, height: 15)
			}
		}
		.accessibilityElement(children: .ignore)
		.accessibilityLabel(scene.spoken)
	}
}

/// The compact presentation's trailing side: elapsed time while agents work
/// (the word alone when the text did not open, since the time beside the
/// seal is not the host's to vouch for), the question while one waits, how
/// the last one ended. Where the island has little width to give, a symbol
/// says the phase instead.
struct IslandCompactTrailing: View {
	/// What to show.
	let scene: ActivityScene

	var body: some View {
		if #available(iOS 27.0, *) {
			Adaptive(scene: scene)
		} else {
			IslandStatus(scene: scene, narrow: false)
		}
	}

	@available(iOS 27.0, *)
	private struct Adaptive: View {
		let scene: ActivityScene

		@Environment(\.isDynamicIslandLimitedInWidth) private var narrow

		var body: some View {
			IslandStatus(scene: scene, narrow: narrow)
		}
	}
}

private struct IslandStatus: View {
	let scene: ActivityScene
	let narrow: Bool

	var body: some View {
		let palette = TernPalette(.dark)
		Group {
			if scene.isStale {
				Text("--:--").foregroundStyle(.gray)
			} else if narrow {
				Image(systemName: symbol).foregroundStyle(palette.tone(scene.phase))
			} else {
				switch scene.phase {
				case .working:
					if let since = scene.timer {
						Elapsed(since: since).foregroundStyle(palette.tone(.working))
					} else {
						Text("Working").foregroundStyle(palette.tone(.working))
					}
				case .waiting:
					Text(scene.questionShort)
						.foregroundStyle(palette.tone(.waiting))
						.minimumScaleFactor(0.8)
				case .finished:
					if let done = scene.done, done.added > 0 || done.removed > 0 {
						Text(done.added > 0 ? "+\(done.added)" : "−\(done.removed)")
							.monospacedDigit()
							.foregroundStyle(palette.tone(.finished))
					} else {
						Text("Done").foregroundStyle(palette.tone(.finished))
					}
				case .failed:
					Text("Failed").foregroundStyle(palette.tone(.failed))
				}
			}
		}
		.font(.subheadline.weight(.semibold))
		.lineLimit(1)
		.dynamicTypeSize(...DynamicTypeSize.large)
		.accessibilityLabel(scene.isStale ? "Not responding" : scene.isOpen ? scene.status : scene.message)
	}

	private var symbol: String {
		switch scene.phase {
		case .working: "ellipsis"
		case .waiting: "questionmark"
		case .finished: "checkmark"
		case .failed: "exclamationmark"
		}
	}
}

/// The expanded presentation's top left, beside the camera: crisp vendor
/// glyph(s) (or Tern's mark) and the model or agent count.
struct IslandExpandedLeading: View {
	/// What to show.
	let scene: ActivityScene

	var body: some View {
		let palette = TernPalette(.dark)
		HStack(spacing: 6) {
			if scene.isOpen, !scene.agents.isEmpty, !scene.isStale {
				if scene.agents.count == 1, let lead = scene.lead {
					AgentGlyph(vendor: lead.vendor, app: lead.app, phase: lead.phase, palette: palette)
						.frame(width: 15, height: 15)
				} else {
					HStack(spacing: 3) {
						ForEach(Array(scene.agents.prefix(3).enumerated()), id: \.offset) { _, agent in
							AgentGlyph(vendor: agent.vendor, app: agent.app, phase: agent.phase, palette: palette)
								.frame(width: 13, height: 13)
						}
					}
				}
				Text(leadingLabel)
					.font(.subheadline.weight(.semibold))
					.foregroundStyle(.primary)
					.lineLimit(1)
			} else {
				TernMark()
					.fill(scene.isStale ? Color.gray : palette.tone(scene.phase))
					.frame(width: 22, height: 16)
				if !scene.isStale, scene.isOpen {
					StatusChip(text: scene.status, phase: scene.phase, palette: palette)
				}
			}
		}
		.padding(.leading, 6)
		.padding(.top, 2)
		.dynamicTypeSize(...DynamicTypeSize.large)
		.accessibilityElement(children: .ignore)
		.accessibilityLabel(scene.spoken)
	}

	private var leadingLabel: String {
		if scene.agents.count > 1 {
			return "\(scene.agents.count) agents"
		}
		if let model = scene.lead?.model, !model.isEmpty {
			return model
		}
		return scene.label ?? scene.status
	}
}

/// The expanded presentation's top right: the timer, borderless Done check,
/// or the agents still working when no time is counted.
struct IslandExpandedTrailing: View {
	/// What to show.
	let scene: ActivityScene

	var body: some View {
		let palette = TernPalette(.dark)
		Group {
			if let since = scene.timer {
				Elapsed(since: since)
					.font(.subheadline.weight(.semibold))
					.foregroundStyle(palette.tone(scene.phase))
			} else if scene.phase == .finished, !scene.isStale {
				HStack(spacing: 4) {
					Image(systemName: "checkmark.circle.fill")
						.font(.caption.weight(.semibold))
					Text("Done")
						.font(.subheadline.weight(.semibold))
				}
				.foregroundStyle(palette.tone(.finished))
			} else if let also = scene.alsoWorking, !scene.isStale {
				Text(also).font(.caption).foregroundStyle(.secondary).lineLimit(1)
			}
		}
		.padding(.trailing, 6)
		.padding(.top, 2)
		.dynamicTypeSize(...DynamicTypeSize.large)
		.accessibilityHidden(true)
	}
}

/// The expanded presentation below the camera: phase-aware headline, progress
/// bar or receipt pills, and interactive answer buttons while waiting.
@available(iOS 17.2, *)
struct IslandExpandedBottom: View {
	/// What to show.
	let scene: ActivityScene

	var body: some View {
		let palette = TernPalette(.dark)
		Group {
			switch scene.phase {
			case .waiting:
				waitingBottom(palette)
			case .working:
				if scene.isOpen, !scene.agents.isEmpty {
					workingBottom(palette)
				} else {
					legacyBottom(palette)
				}
			case .finished:
				if scene.isOpen, scene.done?.hasMetrics == true || scene.title != nil {
					finishedBottom(palette)
				} else {
					legacyBottom(palette)
				}
			case .failed:
				legacyBottom(palette)
			}
		}
		.opacity(scene.isStale ? 0.7 : 1)
		.padding(.horizontal, 6)
		.padding(.top, 4)
		.padding(.bottom, 4)
		.dynamicTypeSize(...(scene.ask == nil ? DynamicTypeSize.xxLarge : .large))
		.accessibilityElement(children: .contain)
	}

	private func waitingBottom(_ palette: TernPalette) -> some View {
		VStack(alignment: .leading, spacing: 0) {
			if scene.isStale {
				staleRow
			}
			Text(scene.headline)
				.font(.subheadline.weight(.semibold))
				.foregroundStyle(.primary)
				.lineLimit(2)
				.frame(maxWidth: .infinity, alignment: .leading)
				.accessibilityHidden(true)
			if let detail = scene.shownDetail {
				Text(detail)
					.font(.caption)
					.foregroundStyle(.secondary)
					.lineLimit(1)
					.truncationMode(.tail)
					.padding(.top, 2)
					.accessibilityHidden(true)
			}
			if let ask = scene.ask {
				AnswerButtons(
					grant: scene.grant, ask: ask, palette: palette, height: 36, cornerRadius: 16
				)
				.padding(.top, 10)
			}
		}
	}

	private func workingBottom(_ palette: TernPalette) -> some View {
		VStack(alignment: .leading, spacing: 0) {
			if scene.isStale {
				staleRow
			}
			Text(scene.headline)
				.font(.subheadline.weight(.semibold))
				.foregroundStyle(.primary)
				.lineLimit(1)
				.truncationMode(.tail)
				.frame(maxWidth: .infinity, alignment: .leading)
				.accessibilityHidden(true)
			if scene.agents.count >= 2 {
				VStack(spacing: 4) {
					ForEach(Array(scene.agents.prefix(2).enumerated()), id: \.offset) { _, agent in
						AgentLane(agent: agent, palette: palette)
					}
				}
				.padding(.top, 6)
				.accessibilityHidden(true)
			} else if let only = scene.lead {
				if only.progress != nil {
					SegmentedProgressBar(agents: [only], palette: palette, height: 4)
						.padding(.top, 6)
						.accessibilityHidden(true)
				}
				if let summary = workingSummary {
					Text(summary)
						.font(.caption)
						.foregroundStyle(.secondary)
						.monospacedDigit()
						.lineLimit(1)
						.truncationMode(.tail)
						.padding(.top, 5)
						.accessibilityHidden(true)
				}
			}
		}
	}

	private var workingSummary: String? {
		var parts: [String] = []
		for agent in scene.agents.prefix(3) {
			let name = !agent.model.isEmpty ? agent.model : agent.app
			if !name.isEmpty, let tokens = agent.tokens {
				parts.append("\(name) \(ActivityScene.formatTokens(tokens))")
			} else if !name.isEmpty {
				parts.append(name)
			} else if let tokens = agent.tokens {
				parts.append("\(ActivityScene.formatTokens(tokens)) tok")
			}
		}
		if scene.totalSubagents > 0 {
			parts.append("+\(scene.totalSubagents) \(scene.totalSubagents == 1 ? "sub" : "subs")")
		}
		return parts.isEmpty ? nil : parts.joined(separator: " · ")
	}

	private func finishedBottom(_ palette: TernPalette) -> some View {
		VStack(alignment: .leading, spacing: 0) {
			if scene.isStale {
				staleRow
			}
			Text(scene.headline)
				.font(.callout.weight(.semibold))
				.foregroundStyle(.primary)
				.lineLimit(2)
				.frame(maxWidth: .infinity, alignment: .leading)
				.accessibilityHidden(true)
			if let done = scene.done, done.hasMetrics {
				ReceiptRow(done: done, palette: palette)
					.padding(.top, 6)
					.accessibilityHidden(true)
			}
		}
	}

	private var staleRow: some View {
		HStack {
			Spacer()
			LastSeen(date: scene.lastSeen)
				.font(.caption)
				.foregroundStyle(.secondary)
				.fixedSize()
		}
		.padding(.bottom, 2)
		.accessibilityHidden(true)
	}

	private func legacyBottom(_ palette: TernPalette) -> some View {
		ViewThatFits(in: .vertical) {
			if scene.label != nil || scene.host != nil {
				legacyContent(who: true, palette: palette)
			}
			legacyContent(who: false, palette: palette)
		}
	}

	private func legacyContent(who: Bool, palette: TernPalette) -> some View {
		VStack(alignment: .leading, spacing: 0) {
			if who || scene.isStale {
				WhoRow(scene: scene, note: scene.timer == nil ? nil : scene.alsoWorking) {
					EmptyView()
				} tail: {
					if scene.isStale {
						LastSeen(date: scene.lastSeen)
							.font(.caption)
							.foregroundStyle(.secondary)
							.fixedSize()
					}
				}
				.padding(.bottom, 2)
				.accessibilityHidden(true)
			}
			MessageText(scene: scene)
				.accessibilityHidden(true)
			if let ask = scene.ask {
				AnswerButtons(grant: scene.grant, ask: ask, palette: palette, height: 36)
					.padding(.top, 8)
			}
		}
	}
}
