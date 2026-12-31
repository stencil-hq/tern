import AVFAudio
import MediaPlayer
import UIKit

// iOS reports a level, not a button. Only try to put it back if the same
// focused terminal took the key and the same output is still in use.
@MainActor
private final class VolumeNavigation: NSObject {
	static var current: VolumeNavigation?
	private var observation: NSKeyValueObservation?
	private let session = AVAudioSession.sharedInstance()
	private let control = MPVolumeView(frame: CGRect(x: 0, y: 0, width: 160, height: 32))
	private var steps = VolumeSteps()
	private var output: String?

	func start(in view: UIView, _ send: @escaping @convention(c) (Bool) -> Bool) {
		// Mix rather than interrupt other apps when activating the default
		// session. Never deactivate it on focus loss: playback shares it.
		let category = session.category
		if category == .soloAmbient || category == .ambient {
			do {
				if category == .soloAmbient { try session.setCategory(.ambient) }
				try session.setActive(true)
			} catch {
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
		NotificationCenter.default.addObserver(
			self, selector: #selector(stop(_:)),
			name: UIScene.didDisconnectNotification, object: nil)
		observation = session.observe(\.outputVolume, options: [.old, .new]) { [weak self] _, change in
			guard let old = change.oldValue, let new = change.newValue, old != new else { return }
			DispatchQueue.main.async { [weak self] in
				// A change queued for a previous focus must not reach a new pane.
				guard let self, Self.current === self, self.control.window?.isKeyWindow == true,
					UIApplication.shared.applicationState == .active
				else { return }
				let route = self.session.currentRoute.outputs.first?.uid
				guard let route, route == self.output else {
					self.output = route
					self.steps = VolumeSteps()
					return
				}
				guard let slider = self.control.subviews.compactMap({ $0 as? UISlider }).first,
					slider.isEnabled, !slider.isTracking
				else { return }
				guard
					let target = self.steps.change(
						from: old, to: new, current: self.session.outputVolume,
						now: ProcessInfo.processInfo.systemUptime, send: send
					), Self.current === self, self.session.outputVolume == new,
					self.session.currentRoute.outputs.first?.uid == route
				else { return }
				slider.setValue(target, animated: false)
				slider.sendActions(for: .valueChanged)
				slider.sendActions(for: .touchUpInside)
			}
		}
	}

	@objc func stop(_ notification: Notification? = nil) {
		observation?.invalidate()
		observation = nil
		control.removeFromSuperview()
		NotificationCenter.default.removeObserver(self)
		Self.current = nil
	}
}

// Called on the main thread on each focus transition. A nil receiver stops
// observation. The callback runs only on the main thread, never inline.
@_cdecl("tern_observe_volume")
@MainActor
public func observeVolume(_ view: UIView, _ send: (@convention(c) (Bool) -> Bool)?) {
	VolumeNavigation.current?.stop()
	guard let send else { return }
	let observer = VolumeNavigation()
	VolumeNavigation.current = observer
	observer.start(in: view, send)
}
