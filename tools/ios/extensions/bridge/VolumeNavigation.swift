import AVFAudio
import MediaPlayer
import UIKit
import os

// Navigation drops the old pane before observing the new one. Put both
// operations on one FIFO so a slow activation cannot outlive its restore.
// Only this queue touches the mutable session state.
private final class VolumeAudio: @unchecked Sendable {
	private static let queue = DispatchQueue(label: "volume-navigation")

	private struct Configuration: Equatable {
		let category: AVAudioSession.Category
		let mode: AVAudioSession.Mode
		let options: AVAudioSession.CategoryOptions
	}

	private var session = VolumeSession<Configuration>(
		read: {
			let audio = AVAudioSession.sharedInstance()
			let category = audio.category
			var options = audio.categoryOptions
			// Ambient always mixes, even when the system omits the implicit flag.
			if category == .ambient { options.remove(.mixWithOthers) }
			return Configuration(category: category, mode: audio.mode, options: options)
		},
		write: { config in
			try AVAudioSession.sharedInstance().setCategory(
				config.category, mode: config.mode, options: config.options)
		})

	func activate(_ ready: @escaping @MainActor @Sendable () -> Void) -> DispatchWorkItem {
		let work = DispatchWorkItem { [self] in
			let active = session.activate(
				mixing: { config in
					switch config.category {
					case .soloAmbient:
						return Configuration(category: .ambient, mode: .default, options: [])
					case .ambient: return config
					default: return nil  // Observe without touching another user's playback.
					}
				},
				start: { try AVAudioSession.sharedInstance().setActive(true) })
			if active { DispatchQueue.main.async { ready() } }
		}
		Self.queue.async(execute: work)
		return work
	}

	func suspend() {
		Self.queue.async { [self] in session.restore() }
	}
}

// The attached terminal owns this observer. Stopping it cancels pending
// work even when focus changes inside the synchronous input callback.
@MainActor
private final class VolumeNavigation {
	private var observation: NSKeyValueObservation?
	private let session = AVAudioSession.sharedInstance()
	private let audio = VolumeAudio()
	private var activation: DispatchWorkItem?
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

	private func activate() {
		guard view != nil else { return }
		let generation = self.generation
		// On failure wait for an interruption end, media reset or the next
		// scene activation (window focus recreates the subscription).
		activation = audio.activate { [weak self] in
			guard let self, self.generation == generation, let view = self.view else { return }
			self.observe(in: view, generation: generation)
		}
	}

	private func observe(in view: UIView, generation: UInt64) {
		// The system slider needs a window. Its presence and subview layout
		// aren't guaranteed, for example on fixed-volume routes.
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
		activation?.cancel()
		activation = nil
		audio.suspend()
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
