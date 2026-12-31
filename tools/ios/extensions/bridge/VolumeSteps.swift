// A write to the system slider comes back through the same observer as a
// button press. Never send a second key or undo our own restoration.
struct VolumeSteps {
	private var echo: (from: Float, to: Float, until: Double)?
	private var burst: (first: Float, last: Float)?

	/// Return a slider target only for the last handled step in a batch of
	/// notifications queued before the main thread caught up.
	mutating func change(
		from old: Float, to new: Float, current: Float, now: Double, send: (Bool) -> Bool
	) -> Float? {
		guard old != new else { return nil }
		let pending = echo
		echo = nil
		if let pending, now <= pending.until, old == pending.from, abs(new - pending.to) < 0.001 {
			return nil
		}
		let first = burst?.last == old ? burst?.first ?? old : old
		burst = nil
		// Leave large changes (for example, dragging a slider) alone.
		guard abs(new - old) <= 0.063, send(new > old) else { return nil }
		guard new == current else {
			burst = (first, new)
			return nil
		}
		guard first != new else { return nil }
		echo = (new, first, now + 0.5)
		return first
	}
}
