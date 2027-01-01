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
	private let control = MPVolumeView(frame: CGRect(x: 0, y: 0, width: 160, height: 32))
	private var steps = VolumeSteps()
	private var output: String?
	private let sequence = OSAllocatedUnfairLock(initialState: UInt64(0))

	func start(
		in view: UIView, send: @escaping @convention(c) (UIView, Bool) -> Bool, delay: Double = 1
	) {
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
				DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self, weak view] in
					guard let self, let view else { return }
					self.start(in: view, send: send, delay: min(30, delay * 2))
				}
				return
			}
		}
		// The system slider needs a window. Its presence and subview layout
		// aren't guaranteed, for example on fixed-volume routes.
		control.alpha = 0.01
		control.isUserInteractionEnabled = false
		control.accessibilityElementsHidden = true
		view.addSubview(control)
		control.layoutIfNeeded()
		output = session.currentRoute.outputs.first?.uid
		// KVO can arrive off the main thread. Number and enqueue together:
		// seeing the same volume twice doesn't mean the queue is drained.
		observation = session.observe(\.outputVolume, options: [.old, .new]) {
			[weak self, sequence] _, change in
			guard let self, let old = change.oldValue, let new = change.newValue, old != new else {
				return
			}
			sequence.withLock { latest in
				latest &+= 1
				let number = latest
				DispatchQueue.main.async { [weak self] in
					self?.changed(from: old, to: new, number: number, send: send)
				}
			}
		}
	}

	private func changed(
		from old: Float, to new: Float, number: UInt64, send: @convention(c) (UIView, Bool) -> Bool
	) {
		guard let view = control.superview, view.window?.isKeyWindow == true,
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
		guard
			let target = steps.change(
				from: old, to: new, isLatest: latest, now: ProcessInfo.processInfo.systemUptime,
				send: { send(view, $0) }
			), observation != nil, session.outputVolume == new,
			session.currentRoute.outputs.first?.uid == route, sequence.withLock({ $0 == number })
		else { return }
		steps.expectEcho(to: target, now: ProcessInfo.processInfo.systemUptime)
		slider.setValue(target, animated: false)
		slider.sendActions(for: .valueChanged)
		slider.sendActions(for: .touchUpInside)
	}

	func stop() {
		observation?.invalidate()
		observation = nil
		control.removeFromSuperview()
	}
}

// The client retains this subscription until focus changes or it detaches.
@_cdecl("tern_observe_volume")
@MainActor
public func observeVolume(_ view: UIView, _ send: @escaping @convention(c) (UIView, Bool) -> Bool)
	-> UnsafeMutableRawPointer
{
	let observer = VolumeNavigation()
	observer.start(in: view, send: send)
	return Unmanaged.passRetained(observer).toOpaque()
}

@_cdecl("tern_stop_volume")
@MainActor
public func stopVolume(_ handle: UnsafeMutableRawPointer) {
	Unmanaged<VolumeNavigation>.fromOpaque(handle).takeRetainedValue().stop()
}
