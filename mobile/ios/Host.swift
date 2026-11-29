// The iOS shell: a scene with one view whose CAMetalLayer Rune draws into (see src/ios.rs).
// It forwards touches, the keyboard, safe-area and keyboard insets and dark mode, and does
// what the app asks of the system (copy text, open a link).

import UIKit

@_silgen_name("dumbot_ios_start")
func dumbot_ios_start(_ layer: UnsafeMutableRawPointer, _ w: Float, _ h: Float, _ scale: Float, _ dark: Bool) -> Bool
@_silgen_name("dumbot_ios_tick") func dumbot_ios_tick() -> Int32
@_silgen_name("dumbot_ios_resize") func dumbot_ios_resize(_ w: Float, _ h: Float, _ scale: Float)
@_silgen_name("dumbot_ios_insets")
func dumbot_ios_insets(_ top: Float, _ right: Float, _ bottom: Float, _ left: Float, _ keyboard: Float)
@_silgen_name("dumbot_ios_dark") func dumbot_ios_dark(_ dark: Bool)
@_silgen_name("dumbot_ios_touch") func dumbot_ios_touch(_ id: UInt64, _ phase: Int32, _ x: Float, _ y: Float, _ time: Double)
@_silgen_name("dumbot_ios_insert_text") func dumbot_ios_insert_text(_ text: UnsafePointer<CChar>)
@_silgen_name("dumbot_ios_delete_backward") func dumbot_ios_delete_backward()
@_silgen_name("dumbot_ios_take") func dumbot_ios_take(_ kind: Int32) -> UnsafeMutablePointer<CChar>?
@_silgen_name("dumbot_ios_free") func dumbot_ios_free(_ s: UnsafeMutablePointer<CChar>?)

final class RuneView: UIView, UIKeyInput {
    override class var layerClass: AnyClass { CAMetalLayer.self }

    private var started = false
    private var link: CADisplayLink?
    private var keyboard: CGFloat = 0

    override init(frame: CGRect) {
        super.init(frame: frame)
        isMultipleTouchEnabled = true
        contentScaleFactor = UIScreen.main.scale
        NotificationCenter.default.addObserver(
            self, selector: #selector(keyboardChanged(_:)),
            name: UIResponder.keyboardWillChangeFrameNotification, object: nil)
        NotificationCenter.default.addObserver(
            self, selector: #selector(keyboardHidden(_:)),
            name: UIResponder.keyboardWillHideNotification, object: nil)
        // Metal can't draw in the background.
        NotificationCenter.default.addObserver(
            forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main
        ) { [weak self] _ in self?.link?.isPaused = true }
        NotificationCenter.default.addObserver(
            forName: UIApplication.willEnterForegroundNotification, object: nil, queue: .main
        ) { [weak self] _ in self?.link?.isPaused = false }
    }

    required init?(coder: NSCoder) { fatalError() }

    private var dark: Bool { traitCollection.userInterfaceStyle == .dark }

    override func layoutSubviews() {
        super.layoutSubviews()
        let scale = Float(window?.screen.scale ?? UIScreen.main.scale)
        let (w, h) = (Float(bounds.width), Float(bounds.height))
        guard w > 0, h > 0 else { return }
        if !started {
            let layer = Unmanaged.passUnretained(self.layer).toOpaque()
            started = dumbot_ios_start(layer, w, h, scale, dark)
            guard started else { return }
            let link = CADisplayLink(target: self, selector: #selector(tick))
            link.add(to: .main, forMode: .common)
            self.link = link
        } else {
            dumbot_ios_resize(w, h, scale)
        }
        sendInsets()
    }

    override func safeAreaInsetsDidChange() {
        super.safeAreaInsetsDidChange()
        sendInsets()
    }

    override func traitCollectionDidChange(_ previous: UITraitCollection?) {
        super.traitCollectionDidChange(previous)
        if started { dumbot_ios_dark(dark) }
    }

    private func sendInsets() {
        guard started else { return }
        let i = safeAreaInsets
        dumbot_ios_insets(Float(i.top), Float(i.right), Float(i.bottom), Float(i.left), Float(keyboard))
    }

    @objc private func keyboardChanged(_ n: Notification) {
        guard let end = (n.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? NSValue)?.cgRectValue,
              let window else { return }
        let frame = convert(end, from: window.screen.coordinateSpace)
        keyboard = max(0, bounds.maxY - frame.minY)
        sendInsets()
    }

    @objc private func keyboardHidden(_ n: Notification) {
        keyboard = 0
        sendInsets()
    }

    @objc private func tick() {
        let wantsKeyboard = dumbot_ios_tick() != 0
        if wantsKeyboard && !isFirstResponder {
            becomeFirstResponder()
        } else if !wantsKeyboard && isFirstResponder {
            resignFirstResponder()
        }
        if let s = dumbot_ios_take(0) {
            UIPasteboard.general.string = String(cString: s)
            dumbot_ios_free(s)
        }
        while let s = dumbot_ios_take(1) {
            if let url = URL(string: String(cString: s)) {
                UIApplication.shared.open(url)
            }
            dumbot_ios_free(s)
        }
    }

    // ---- touches

    private func send(_ touches: Set<UITouch>, _ phase: Int32) {
        for t in touches {
            let p = t.location(in: self)
            let id = UInt64(UInt(bitPattern: ObjectIdentifier(t).hashValue))
            dumbot_ios_touch(id, phase, Float(p.x), Float(p.y), t.timestamp)
        }
    }

    override func touchesBegan(_ t: Set<UITouch>, with e: UIEvent?) { send(t, 0) }
    override func touchesMoved(_ t: Set<UITouch>, with e: UIEvent?) { send(t, 1) }
    override func touchesEnded(_ t: Set<UITouch>, with e: UIEvent?) { send(t, 2) }
    override func touchesCancelled(_ t: Set<UITouch>, with e: UIEvent?) { send(t, 3) }

    // ---- the keyboard

    override var canBecomeFirstResponder: Bool { true }
    var hasText: Bool { true }
    var autocorrectionType: UITextAutocorrectionType = .no
    var autocapitalizationType: UITextAutocapitalizationType = .none
    var smartQuotesType: UITextSmartQuotesType = .no
    var smartDashesType: UITextSmartDashesType = .no

    func insertText(_ text: String) {
        text.withCString { dumbot_ios_insert_text($0) }
    }

    func deleteBackward() { dumbot_ios_delete_backward() }
}

final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?

    func scene(_ scene: UIScene, willConnectTo session: UISceneSession,
               options: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let window = UIWindow(windowScene: scene)
        let controller = UIViewController()
        controller.view = RuneView(frame: window.bounds)
        window.rootViewController = controller
        window.makeKeyAndVisible()
        self.window = window
    }
}

@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    func application(_ application: UIApplication,
                     configurationForConnecting session: UISceneSession,
                     options: UIScene.ConnectionOptions) -> UISceneConfiguration {
        let config = UISceneConfiguration(name: nil, sessionRole: session.role)
        config.delegateClass = SceneDelegate.self
        return config
    }
}
