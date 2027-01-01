// Borrow the process's audio configuration only if we need to change it.
// A failed activation must undo the change just like a normal suspension.
struct VolumeSession<Configuration: Equatable> {
	private let read: () -> Configuration
	private let write: (Configuration) throws -> Void
	private var change: (original: Configuration, installed: Configuration)?

	init(read: @escaping () -> Configuration, write: @escaping (Configuration) throws -> Void) {
		self.read = read
		self.write = write
	}

	mutating func activate(
		mixing: (Configuration) -> Configuration?, start: () throws -> Void
	) -> Bool {
		let original = read()
		guard let target = mixing(original) else { return true }
		do {
			if target != original {
				try write(target)
				// Another audio user may already have taken over.
				guard read() == target else { return false }
				change = (original, target)
			}
			try start()
			return true
		} catch {
			restore()
			return false
		}
	}

	mutating func restore() {
		guard let change else { return }
		self.change = nil
		guard read() == change.installed else { return }
		try? write(change.original)
	}
}

// A write to the system slider comes back through the same observer as a
// button press. Never send a second key or undo our own restoration.
struct VolumeSteps {
	private var echo: (to: Float, until: Double)?
	private var burst: (first: Float, last: Float, until: Double)?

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
		// A skipped notification must not carry a baseline into a later gesture.
		let first: Float
		if let burst, burst.last == old, now <= burst.until {
			first = burst.first
		} else {
			first = old
		}
		burst = nil
		// Leave large changes (for example, dragging a slider) alone.
		guard abs(new - old) <= 0.063, send(new > old) else { return nil }
		// Send intervening presses but never start a second write.
		guard echo == nil, first != new else { return nil }
		burst = (first, new, now + 0.5)
		return isLatest ? first : nil
	}

	/// Call only after rechecking focus, route and volume, just before writing.
	mutating func expectEcho(to target: Float, now: Double) {
		burst = nil
		echo = (target, now + 0.5)
	}
}
