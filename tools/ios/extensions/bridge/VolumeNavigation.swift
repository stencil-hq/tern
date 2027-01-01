import AVFAudio
import MediaPlayer
import UIKit
import os

// The attached terminal owns this observer. Stopping it cancels pending
// work even when focus changes inside the synchronous input callback.
@MainActor
private final class VolumeNavigation {
	private var observation: NSKeyValueObservation?
	private let session = AVAudioSession.sharedInstance()
	private weak var view: UIView?
	private let send: @convention(c) (UIView, Bool) -> Bool
	private var control: MPVolumeView?
	private var steps = VolumeSteps()
	private var output: String?
	private var generation: UInt64 = 0
	private var interruption: NSObjectProtocol?
	private var reset: NSObjectProtocol?

	init(in view: UIView, send: @escaping @convention(c) (UIView, Bool) -> Bool) {
		self.view = view
		self.send = send
		let center = NotificationCenter.default
		interruption = center.addObserver(
			forName: AVAudioSession.interruptionNotification, object: session, queue: .main
		) { [weak self] note in
			guard let raw = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt,
				let type = AVAudioSession.InterruptionType(rawValue: raw)
			else { return }
			MainActor.assumeIsolated {
				self?.suspend()
				if type == .ended { self?.activate() }
			}
		}
		reset = center.addObserver(
			forName: AVAudioSession.mediaServicesWereResetNotification, object: nil, queue: .main
		) { [weak self] _ in
			MainActor.assumeIsolated {
				self?.suspend()
				self?.activate()
			}
		}
		activate()
	}

	private func activate(delay: Double = 1) {
		guard let view else { return }
		let generation = self.generation
		// Mix rather than interrupt other apps when activating the default
		// session. Never deactivate it on focus loss: playback shares it.
		let category = session.category
		if category == .soloAmbient || category == .ambient {
			do {
				if category == .soloAmbient { try session.setCategory(.ambient) }
				try session.setActive(true)
			} catch {
				// An interruption can deny activation. Retry even if the pane
				// stays idle. Neither the observer nor the view is kept alive.
				DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self] in
					guard let self, self.generation == generation else { return }
					self.activate(delay: min(30, delay * 2))
				}
				return
			}
		}
		// The system slider needs a window. Its presence and subview layout
		// aren't guaranteed, for example on fixed-volume routes.
		guard generation == self.generation else { return }
		let control = MPVolumeView(frame: CGRect(x: 0, y: 0, width: 160, height: 32))
		self.control = control
		control.alpha = 0.01
		control.isUserInteractionEnabled = false
		control.accessibilityElementsHidden = true
		view.addSubview(control)
		control.layoutIfNeeded()
		output = session.currentRoute.outputs.first?.uid
		steps = VolumeSteps()
		// KVO can run on an audio thread. Only the main queue takes a strong
		// reference to the owner, and only for this activation.
		let sequence = OSAllocatedUnfairLock(initialState: UInt64(0))
		let deliver: @MainActor @Sendable (Float, Float, UInt64) -> Void = {
			[weak self] old, new, number in
			guard let self, self.generation == generation else { return }
			self.changed(from: old, to: new, number: number, sequence: sequence)
		}
		observation = session.observe(\.outputVolume, options: [.old, .new]) { _, change in
			guard let old = change.oldValue, let new = change.newValue, old != new else { return }
			// Number and enqueue together: a level can repeat in a burst.
			sequence.withLock { latest in
				latest &+= 1
				let number = latest
				DispatchQueue.main.async { deliver(old, new, number) }
			}
		}
	}

	private func changed(
		from old: Float, to new: Float, number: UInt64, sequence: OSAllocatedUnfairLock<UInt64>
	) {
		guard let control, let view = control.superview, view.window?.isKeyWindow == true,
			view.window?.windowScene?.activationState == .foregroundActive
		else { return }
		let route = session.currentRoute.outputs.first?.uid
		guard let route, route == output else {
			output = route
			steps = VolumeSteps()
			return
		}
		guard let slider = control.subviews.first(where: { $0 is UISlider }) as? UISlider,
			slider.isEnabled, !slider.isTracking
		else { return }
		let latest = sequence.withLock { $0 == number }
		// Sending can reenter the host and replace this subscription.
		var next = steps
		let target = next.change(
			from: old, to: new, isLatest: latest, now: ProcessInfo.processInfo.systemUptime,
			send: { send(view, $0) }
		)
		guard self.control === control else { return }
		steps = next
		guard let target else { return }
		let unchanged =
			session.outputVolume == new && session.currentRoute.outputs.first?.uid == route
		guard sequence.withLock({ $0 == number }) else { return }
		guard unchanged else {
			steps = VolumeSteps()
			return
		}
		steps.expectEcho(to: target, now: ProcessInfo.processInfo.systemUptime)
		slider.setValue(target, animated: false)
		slider.sendActions(for: .valueChanged)
		slider.sendActions(for: .touchUpInside)
	}

	private func suspend() {
		generation &+= 1
		observation?.invalidate()
		observation = nil
		control?.removeFromSuperview()
		control = nil
	}

	func stop() {
		view = nil
		if let interruption { NotificationCenter.default.removeObserver(interruption) }
		if let reset { NotificationCenter.default.removeObserver(reset) }
		suspend()
	}
}

// The client retains this subscription until focus changes or it detaches.
@_cdecl("tern_observe_volume")
@MainActor
public func observeVolume(_ view: UIView, _ send: @escaping @convention(c) (UIView, Bool) -> Bool)
	-> UnsafeMutableRawPointer
{
	let observer = VolumeNavigation(in: view, send: send)
	return Unmanaged.passRetained(observer).toOpaque()
}

@_cdecl("tern_stop_volume")
@MainActor
public func stopVolume(_ handle: UnsafeMutableRawPointer) {
	Unmanaged<VolumeNavigation>.fromOpaque(handle).takeRetainedValue().stop()
}
