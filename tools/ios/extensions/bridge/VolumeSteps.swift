// A write to the system slider comes back through the same observer as a
// button press. Never send a second key or undo our own restoration.
struct VolumeSteps {
	private var echo: (to: Float, until: Double)?
	private var burst: (first: Float, last: Float)?

	/// The same level can occur twice in a batch. Only the latest notification
	/// can propose a write, and another press during send can still cancel it.
	mutating func change(
		from old: Float, to new: Float, isLatest: Bool, now: Double, send: (Bool) -> Bool
	) -> Float? {
		guard old != new else { return nil }
		if let echo {
			// A press can change the starting level while the write is in flight.
			if now > echo.until {
				self.echo = nil
			} else if abs(new - echo.to) < 0.001 {
				self.echo = nil
				return nil
			}
		}
		let first = burst?.last == old ? burst?.first ?? old : old
		burst = nil
		// Leave large changes (for example, dragging a slider) alone.
		guard abs(new - old) <= 0.063, send(new > old) else { return nil }
		// Send intervening presses but never start a second write.
		guard echo == nil, first != new else { return nil }
		burst = (first, new)
		return isLatest ? first : nil
	}

	/// Call only after rechecking focus, route and volume, just before writing.
	mutating func expectEcho(to target: Float, now: Double) {
		burst = nil
		echo = (target, now + 0.5)
	}
}
