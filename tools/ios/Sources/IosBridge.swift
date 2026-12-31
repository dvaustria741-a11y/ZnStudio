import AVFoundation
import CoreText
import Darwin
import Foundation
import GameController
import Metal
import ObjectiveC
import os
import UIKit
import UniformTypeIdentifiers

private let iosTextTraitNone: @convention(c) (UnsafeRawPointer, Selector) -> Int = { _, _ in
    UITextAutocapitalizationType.none.rawValue
}
private let iosTextTraitNo: @convention(c) (UnsafeRawPointer, Selector) -> Int = { _, _ in
    UITextAutocorrectionType.no.rawValue
}

private typealias OrigPressesImp = @convention(c) (
    UnsafeMutableRawPointer,
    Selector,
    UnsafeMutableRawPointer,
    UnsafeMutableRawPointer?
) -> Void

private typealias OrigCanPerformImp = @convention(c) (
    UnsafeMutableRawPointer,
    Selector,
    Selector,
    UnsafeMutableRawPointer?
) -> Bool

private typealias OrigBoolNoArgImp = @convention(c) (
    UnsafeMutableRawPointer,
    Selector
) -> Bool

private typealias OrigOpenUrlImp = @convention(c) (
    UnsafeMutableRawPointer,
    Selector,
    UnsafeMutableRawPointer,
    UnsafeMutableRawPointer,
    UnsafeMutableRawPointer
) -> Bool

private typealias ObjcExceptionCallback = @convention(c) (
    UnsafePointer<CChar>,
    UnsafePointer<CChar>,
    UnsafePointer<CChar>
) -> Void

private var gPreviousObjCExceptionHandler: (@convention(c) (NSException) -> Void)?
private var gObjcExceptionCb: ObjcExceptionCallback?

private let rustudioUncaughtObjCExceptionHandler: @convention(c) (NSException) -> Void = { exception in
    let name = exception.name.rawValue
    let reason = exception.reason ?? ""
    let stack = exception.callStackSymbols.joined(separator: "\n")
    RustudioIosBridge.shared.recordUncaughtException(name: name, reason: reason, stack: stack)
    gPreviousObjCExceptionHandler?(exception)
}

/// Real `UIApplicationDelegate` instantiated by `UIApplicationMain` (wired via
/// vendored `winit`). Handles cold- and warm-launch document opens from the iOS
/// Files app, AirDrop, Discord, and the Share Sheet.
@objc(RustudioAppDelegate)
public final class RustudioAppDelegate: NSObject, UIApplicationDelegate {
    public override init() {
        super.init()
    }

    public func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        if let url = launchOptions?[.url] as? URL {
            RustudioIosBridge.shared.noteLaunchURL(url)
        }
        return true
    }

    public func application(
        _ application: UIApplication,
        configurationForConnecting connectingSceneSession: UISceneSession,
        options: UIScene.ConnectionOptions
    ) -> UISceneConfiguration {
        let config = UISceneConfiguration(
            name: "Default Configuration",
            sessionRole: connectingSceneSession.role
        )
        config.delegateClass = RustudioSceneDelegate.self
        return config
    }

    public func application(
        _ app: UIApplication,
        open url: URL,
        options: [UIApplication.OpenURLOptionsKey: Any] = [:]
    ) -> Bool {
        RustudioIosBridge.shared.clearLaunchURL()
        return RustudioIosBridge.shared.handleIncomingOpenURL(url)
    }
}

/// Single-scene `UIWindowSceneDelegate` required by iOS/iPadOS 27+ when linked
/// against SDK 27+ (otherwise UIKit aborts in
/// `_UIApplicationEvaluateRuntimeIssueForNoSceneLifecycleAdoption`).
/// Vendored `winit` attaches its `WinitUIWindow` to the connected `UIWindowScene`
/// and assigns `self.window`.
@objc(RustudioSceneDelegate)
public final class RustudioSceneDelegate: UIResponder, UIWindowSceneDelegate {
    @objc public var window: UIWindow?

    public func scene(
        _ scene: UIScene,
        willConnectTo session: UISceneSession,
        options connectionOptions: UIScene.ConnectionOptions
    ) {
        guard let windowScene = scene as? UIWindowScene else { return }
        RustudioIosBridge.shared.attachWindowScene(windowScene, delegate: self)
        for ctx in connectionOptions.urlContexts {
            RustudioIosBridge.shared.noteLaunchURL(ctx.url)
        }
    }

    public func scene(_ scene: UIScene, openURLContexts URLContexts: Set<UIOpenURLContext>) {
        for ctx in URLContexts {
            RustudioIosBridge.shared.clearLaunchURL()
            _ = RustudioIosBridge.shared.handleIncomingOpenURL(ctx.url)
        }
    }

    public func sceneDidBecomeActive(_ scene: UIScene) {
        RustudioIosBridge.shared.onSceneDidBecomeActive()
    }
}

private final class RustudioIosTextPosition: UITextPosition {
    let offset: Int

    init(offset: Int) {
        self.offset = offset
        super.init()
    }

    override func isEqual(_ object: Any?) -> Bool {
        guard let other = object as? RustudioIosTextPosition else { return false }
        return offset == other.offset
    }

    override var hash: Int {
        offset.hashValue
    }
}

private final class RustudioIosTextRange: UITextRange {
    let startPos: RustudioIosTextPosition
    let endPos: RustudioIosTextPosition

    init(start: Int, end: Int) {
        let lo = min(start, end)
        let hi = max(start, end)
        self.startPos = RustudioIosTextPosition(offset: lo)
        self.endPos = RustudioIosTextPosition(offset: hi)
        super.init()
    }

    override var start: UITextPosition { startPos }
    override var end: UITextPosition { endPos }
    override var isEmpty: Bool { startPos.offset == endPos.offset }

    override func isEqual(_ object: Any?) -> Bool {
        guard let other = object as? RustudioIosTextRange else { return false }
        return startPos.offset == other.startPos.offset && endPos.offset == other.endPos.offset
    }

    override var hash: Int {
        var hasher = Hasher()
        hasher.combine(startPos.offset)
        hasher.combine(endPos.offset)
        return hasher.finalize()
    }
}

private final class RustudioIosTextSelectionRect: UITextSelectionRect {
    private let _rect: CGRect
    private let _writingDirection: NSWritingDirection
    private let _containsStart: Bool
    private let _containsEnd: Bool
    private let _isVertical: Bool

    init(
        rect: CGRect,
        containsStart: Bool,
        containsEnd: Bool,
        writingDirection: NSWritingDirection = .leftToRight,
        isVertical: Bool = false
    ) {
        self._rect = rect
        self._writingDirection = writingDirection
        self._containsStart = containsStart
        self._containsEnd = containsEnd
        self._isVertical = isVertical
        super.init()
    }

    override var rect: CGRect { _rect }
    override var writingDirection: NSWritingDirection { _writingDirection }
    override var containsStart: Bool { _containsStart }
    override var containsEnd: Bool { _containsEnd }
    override var isVertical: Bool { _isVertical }
}

private struct SyncedTextRowPayload: Decodable {
    let r: [Double]
    let s: Int
    let e: Int
    let nl: Bool
    let x: [Double]
}

private struct SyncedTextSnapshotPayload: Decodable {
    let widgetId: UInt64
    let editable: Bool
    let multiline: Bool
    let wantKeyboard: Bool
    let keepSelectionResponder: Bool?
    let autocorrect: Bool?
    let fieldRect: [Double]
    let overlays: [[Double]]
    let baseChar: Int
    let totalChars: Int
    let text: String
    let selStart: Int
    let selEnd: Int
    let rows: [SyncedTextRowPayload]
}

/// Full-bounds `UITextInput` + `UITextInteraction` responder that owns the iOS/iPadOS
/// software keyboard and native Apple text selection session:
/// - Apple selection handles, magnifying loupe and edit menu. The focused script
///   editor resolves short taps against its glyphs before native word snapping.
/// - Native iPadOS shortcut bar (`inputAssistantItem`) / iPhone toolbar
///   (`inputAccessoryView`) with Undo, Redo, Select All, Cut, Copy, Paste, Done
/// - Spacebar trackpad floating cursor (`begin/update/endFloatingCursor`)
/// - Marked-text / IME composition support and reliable Return key delivery
/// - Pass-through `hitTest` outside the active focused `TextEdit` rect (and on any
///   overlapping egui popups/pills) so viewport, panels, and scrolling stay unaffected
private final class RustudioIosTextInputView: UIView, UITextInput, UITextInteractionDelegate, UIGestureRecognizerDelegate {
    weak var bridge: RustudioIosBridge?
    weak var inputDelegate: UITextInputDelegate?
    var markedTextStyle: [NSAttributedString.Key: Any]?

    private var markedText: String = ""
    private var floatingLastPoint: CGPoint?
    private var floatingAccumX: CGFloat = 0
    private var floatingAccumY: CGFloat = 0
    private let floatingHaptic = UISelectionFeedbackGenerator()
    private var accessoryToolbar: UIToolbar?
    private var ipadLeadingGroups: [UIBarButtonItemGroup] = []
    private var ipadTrailingGroups: [UIBarButtonItemGroup] = []
    private var hideNativeAccessory: Bool = false
    private var autocorrectEnabled: Bool = false
    private var inputTokenizerStorage: UITextInputStringTokenizer!
    private var textInteraction: UITextInteraction?
    private var scriptTaps = ScriptTapSequence()
    private let scriptTap = UITapGestureRecognizer()
    private let emptyInputView = UIView(frame: .zero)
    private var useEmptyInputView: Bool = false

    // Synced focused egui TextEdit document & per-row geometry.
    private var hasSyncedDocument: Bool = false
    private var syncedWidgetId: UInt64 = 0
    private var isEditableField: Bool = true
    private var isMultilineField: Bool = false
    private var fieldRect: CGRect = .zero
    private var overlayRects: [CGRect] = []
    private var docBaseChar: Int = 0
    private var docTotalChars: Int = 0
    private var docText: String = ""
    private var docUtf16Count: Int = 0
    private var selStartUtf16: Int = 0
    private var selEndUtf16: Int = 0
    private var syncedRows: [SyncedTextRow] = []
    private var isApplyingRustSync: Bool = false
    private var pendingLocalEdit: Bool = false
    private var lastLocalSelectionAt: Date = .distantPast
    private var absorbedTouches = Set<ObjectIdentifier>()
    private(set) var isTextInteractionActive: Bool = false

    // UITextInputTraits — default to raw code/identifier entry; opt in to OS
    // autocorrect & QuickType suggestions for natural-language fields (AI chat).
    var autocapitalizationType: UITextAutocapitalizationType = .none
    var autocorrectionType: UITextAutocorrectionType = .no
    var spellCheckingType: UITextSpellCheckingType = .no
    var smartQuotesType: UITextSmartQuotesType = .no
    var smartDashesType: UITextSmartDashesType = .no
    var smartInsertDeleteType: UITextSmartInsertDeleteType = .no
    var keyboardType: UIKeyboardType = .default
    var returnKeyType: UIReturnKeyType = .default

    var hasActiveMarkedText: Bool { !markedText.isEmpty }
    var hasSyncedSelection: Bool { hasSyncedDocument && selStartUtf16 < selEndUtf16 }

    init(bridge: RustudioIosBridge) {
        self.bridge = bridge
        super.init(frame: .zero)
        self.isUserInteractionEnabled = true
        self.backgroundColor = .clear
        self.tintColor = .systemBlue
        self.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        self.inputTokenizerStorage = UITextInputStringTokenizer(textInput: self)
        configureInputBar()

        let interaction = UITextInteraction(for: .editable)
        interaction.textInput = self
        interaction.delegate = self
        self.addInteraction(interaction)
        self.textInteraction = interaction

        // Resolve a short code tap once, before UIKit can snap to a word
        // boundary or the same tap reaches egui as another click.
        scriptTap.addTarget(self, action: #selector(placeScriptCaret(_:)))
        scriptTap.delegate = self
        scriptTap.allowedTouchTypes = [UITouch.TouchType.direct.rawValue as NSNumber,
                                       UITouch.TouchType.pencil.rawValue as NSNumber]
        scriptTap.delaysTouchesBegan = true
        addGestureRecognizer(scriptTap)
        for gesture in interaction.gesturesForFailureRequirements {
            gesture.require(toFail: scriptTap)
        }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var canBecomeFirstResponder: Bool { true }

    @objc var isEditable: Bool { isEditableField }

    override func becomeFirstResponder() -> Bool {
        let became = super.becomeFirstResponder()
        if became && hasSyncedDocument {
            isApplyingRustSync = true
            inputDelegate?.selectionWillChange(self)
            inputDelegate?.selectionDidChange(self)
            isApplyingRustSync = false
            refreshSelectionDisplay(resetBlink: true)
        }
        return became
    }

    private func refreshSelectionDisplay(resetBlink: Bool) {
        setNeedsLayout()
        if #available(iOS 17.0, *) {
            for interaction in interactions {
                if let display = interaction as? UITextSelectionDisplayInteraction {
                    let shouldBeActive = isFirstResponder && hasSyncedDocument
                    if display.isActivated != shouldBeActive {
                        display.isActivated = shouldBeActive
                    }
                    display.setNeedsSelectionUpdate()
                    display.layoutManagedSubviews()
                    if resetBlink && shouldBeActive && selStartUtf16 == selEndUtf16 {
                        display.cursorView.isBlinking = true
                        display.cursorView.resetBlinkAnimation()
                    }
                }
            }
        }
    }

    override var inputView: UIView? {
        useEmptyInputView ? emptyInputView : nil
    }

    override var inputAccessoryView: UIView? {
        if useEmptyInputView || UIDevice.current.userInterfaceIdiom == .pad || hideNativeAccessory {
            return nil
        }
        return accessoryToolbar
    }

    func setUseEmptyInputView(_ empty: Bool) {
        guard useEmptyInputView != empty else { return }
        useEmptyInputView = empty
        if isFirstResponder {
            reloadInputViews()
        }
    }

    func setNativeAccessoryHidden(_ hidden: Bool) {
        guard hideNativeAccessory != hidden else { return }
        hideNativeAccessory = hidden
        if hidden {
            inputAssistantItem.leadingBarButtonGroups = []
            inputAssistantItem.trailingBarButtonGroups = []
        } else if UIDevice.current.userInterfaceIdiom == .pad {
            inputAssistantItem.leadingBarButtonGroups = ipadLeadingGroups
            inputAssistantItem.trailingBarButtonGroups = ipadTrailingGroups
        }
        if isFirstResponder {
            reloadInputViews()
        }
    }

    func setAutocorrectEnabled(_ enabled: Bool) {
        guard autocorrectEnabled != enabled else { return }
        autocorrectEnabled = enabled
        if enabled {
            autocapitalizationType = .sentences
            autocorrectionType = .yes
            spellCheckingType = .yes
            smartInsertDeleteType = .yes
            smartQuotesType = .no
            smartDashesType = .no
        } else {
            autocapitalizationType = .none
            autocorrectionType = .no
            spellCheckingType = .no
            smartInsertDeleteType = .no
            smartQuotesType = .no
            smartDashesType = .no
        }
        if isFirstResponder {
            if !useEmptyInputView, window?.rootViewController?.presentedViewController == nil {
                // UIKit caches `autocorrectionType` / QuickType bar visibility when a
                // responder becomes first responder; synchronously cycling responder
                // inside the same runloop turn updates traits without hiding the keyboard.
                bridge?.withSuppressedBlur {
                    _ = self.resignFirstResponder()
                    _ = self.becomeFirstResponder()
                }
            } else {
                reloadInputViews()
            }
        }
    }

    override func resignFirstResponder() -> Bool {
        markedText = ""
        endFloatingCursor()
        return super.resignFirstResponder()
    }

    // MARK: - Hit Testing & Touch Forwarding

    private func isNearSelectionHandle(_ point: CGPoint) -> Bool {
        guard hasSyncedDocument, selStartUtf16 < selEndUtf16 else { return false }
        let startCaret = caretRect(for: RustudioIosTextPosition(offset: selStartUtf16))
        let endCaret = caretRect(for: RustudioIosTextPosition(offset: selEndUtf16))
        let grabPad: CGFloat = 28.0
        let startZone = startCaret.insetBy(dx: -grabPad, dy: -grabPad)
        let endZone = endCaret.insetBy(dx: -grabPad, dy: -grabPad)
        return startZone.contains(point) || endZone.contains(point)
    }

    private func pointInOverlay(_ point: CGPoint) -> Bool {
        for r in overlayRects where r.contains(point) {
            return true
        }
        return false
    }

    override func hitTest(_ point: CGPoint, with event: UIEvent?) -> UIView? {
        guard hasSyncedDocument, !fieldRect.isEmpty else {
            return nil
        }
        if pointInOverlay(point) {
            return nil
        }
        // Let UIKit's own selection grabber handle / loupe subviews claim hits first.
        if let subHit = super.hitTest(point, with: event), subHit !== self {
            return subHit
        }
        if isNearSelectionHandle(point) || fieldRect.contains(point) {
            return self
        }
        return nil
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        var forward = Set<UITouch>()
        for touch in touches {
            let pt = touch.location(in: self)
            if isTextInteractionActive || isNearSelectionHandle(pt) {
                absorbedTouches.insert(ObjectIdentifier(touch))
            } else {
                forward.insert(touch)
            }
        }
        if !forward.isEmpty {
            superview?.touchesBegan(forward, with: event)
        }
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        var forward = Set<UITouch>()
        for touch in touches {
            if !absorbedTouches.contains(ObjectIdentifier(touch)) {
                forward.insert(touch)
            }
        }
        if !forward.isEmpty {
            superview?.touchesMoved(forward, with: event)
        }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        var forward = Set<UITouch>()
        for touch in touches {
            let key = ObjectIdentifier(touch)
            if absorbedTouches.remove(key) == nil {
                forward.insert(touch)
            }
        }
        if !forward.isEmpty {
            superview?.touchesEnded(forward, with: event)
        }
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        var forward = Set<UITouch>()
        for touch in touches {
            let key = ObjectIdentifier(touch)
            if absorbedTouches.remove(key) == nil {
                forward.insert(touch)
            }
        }
        if !forward.isEmpty {
            superview?.touchesCancelled(forward, with: event)
        }
    }

    // Both script layouts hide the native accessory in favor of the code
    // toolbar. Leave chat, read-only output and native handle drags alone.
    func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer, shouldReceive touch: UITouch) -> Bool {
        guard gestureRecognizer === scriptTap, touch.view === self, isFirstResponder,
              hideNativeAccessory, hasSyncedDocument, isEditableField, isMultilineField,
              !useEmptyInputView, !hasActiveMarkedText, !isTextInteractionActive,
              !syncedRows.isEmpty else { return false }
        let point = touch.location(in: self)
        return fieldRect.contains(point) && !pointInOverlay(point)
    }

    @objc private func placeScriptCaret(_ tap: UITapGestureRecognizer) {
        let point = tap.location(in: self)
        guard hasSyncedDocument, fieldRect.contains(point),
              let row = syncedRows.closestRow(to: point) else { return }
        let offset = clampOffset(row.closestOffset(toX: point.x))
        let count = scriptTaps.register(offset: offset, point: point, time: ProcessInfo.processInfo.systemUptime)
        if count == 2 && selStartUtf16 == offset && selEndUtf16 == offset {
            select(nil)
        } else {
            inputDelegate?.selectionWillChange(self)
            if count == 3 {
                selectedTextRange = RustudioIosTextRange(start: row.startUtf16, end: row.endUtf16)
            } else {
                selectedTextRange = RustudioIosTextRange(start: offset, end: offset)
            }
            inputDelegate?.selectionDidChange(self)
            refreshSelectionDisplay(resetBlink: count != 3)
        }
    }

    // MARK: - UITextInteractionDelegate

    func interactionShouldBegin(_ interaction: UITextInteraction, at point: CGPoint) -> Bool {
        guard hasSyncedDocument, !fieldRect.isEmpty else { return false }
        if pointInOverlay(point) { return false }
        return isNearSelectionHandle(point) || fieldRect.contains(point)
    }

    func interactionWillBegin(_ interaction: UITextInteraction) {
        isTextInteractionActive = true
    }

    func interactionDidEnd(_ interaction: UITextInteraction) {
        isTextInteractionActive = false
    }

    // MARK: - Rust Snapshot Sync

    private static func makeRect(_ arr: [Double]) -> CGRect {
        guard arr.count >= 4 else { return .zero }
        let x = arr[0]
        let y = arr[1]
        let w = arr[2]
        let h = arr[3]
        guard x.isFinite && y.isFinite && w.isFinite && h.isFinite else { return .zero }
        return CGRect(x: x, y: y, width: max(0, w), height: max(0, h))
    }

    private static func rowsEqual(_ a: [SyncedTextRow], _ b: [SyncedTextRow]) -> Bool {
        guard a.count == b.count else { return false }
        for (lhs, rhs) in zip(a, b) {
            if lhs.rect != rhs.rect
                || lhs.startUtf16 != rhs.startUtf16
                || lhs.endUtf16 != rhs.endUtf16
                || lhs.endsWithNewline != rhs.endsWithNewline
                || lhs.xOffsets != rhs.xOffsets
            {
                return false
            }
        }
        return true
    }

    func applySyncedSnapshot(_ payload: SyncedTextSnapshotPayload) {
        let newFieldRect = Self.makeRect(payload.fieldRect)
        let newOverlays = payload.overlays.map { Self.makeRect($0) }.filter { !$0.isEmpty }
        let newRows: [SyncedTextRow] = payload.rows.map { r in
            SyncedTextRow(
                rect: Self.makeRect(r.r),
                startUtf16: max(0, r.s),
                endUtf16: max(r.s, r.e),
                endsWithNewline: r.nl,
                xOffsets: r.x.map { CGFloat($0) }
            )
        }
        let newUtf16Count = payload.text.utf16.count
        let clampedStart = max(0, min(newUtf16Count, payload.selStart))
        let clampedEnd = max(clampedStart, min(newUtf16Count, payload.selEnd))

        let sameWidget = hasSyncedDocument && syncedWidgetId == payload.widgetId
        let sameDoc = sameWidget && docBaseChar == payload.baseChar && docText == payload.text
        if !sameDoc { scriptTaps = ScriptTapSequence() }
        let recentlyMutatedLocally =
            isTextInteractionActive || Date().timeIntervalSince(lastLocalSelectionAt) < 0.09

        let targetSelStart = (sameDoc && recentlyMutatedLocally) ? selStartUtf16 : clampedStart
        let targetSelEnd = (sameDoc && recentlyMutatedLocally) ? selEndUtf16 : clampedEnd

        let hadPendingLocalEdit = pendingLocalEdit
        pendingLocalEdit = false

        let textChanged = !hasSyncedDocument || !sameDoc
        let selChanged = !hasSyncedDocument || selStartUtf16 != targetSelStart || selEndUtf16 != targetSelEnd
        let rowsChanged = !Self.rowsEqual(syncedRows, newRows)
        let geomChanged = hadPendingLocalEdit || fieldRect != newFieldRect || rowsChanged

        isApplyingRustSync = true
        if textChanged {
            inputDelegate?.textWillChange(self)
        }
        if selChanged || geomChanged {
            inputDelegate?.selectionWillChange(self)
        }

        hasSyncedDocument = true
        syncedWidgetId = payload.widgetId
        isEditableField = payload.editable
        isMultilineField = payload.multiline
        fieldRect = newFieldRect
        overlayRects = newOverlays
        docBaseChar = payload.baseChar
        docTotalChars = payload.totalChars
        docText = payload.text
        docUtf16Count = newUtf16Count
        selStartUtf16 = targetSelStart
        selEndUtf16 = targetSelEnd
        syncedRows = newRows

        if textChanged {
            inputDelegate?.textDidChange(self)
        }
        if selChanged || geomChanged {
            inputDelegate?.selectionDidChange(self)
        }
        isApplyingRustSync = false

        if isFirstResponder && (hadPendingLocalEdit || textChanged || selChanged || geomChanged) {
            refreshSelectionDisplay(resetBlink: hadPendingLocalEdit || textChanged || selChanged || geomChanged)
        }

        // Apply text-input traits before `becomeFirstResponder()` so the soft
        // keyboard opens with the right QuickType / autocorrect configuration.
        setAutocorrectEnabled(payload.autocorrect ?? false)

        // Manage first responder & soft keyboard without ever flickering.
        if payload.wantKeyboard && payload.editable {
            setUseEmptyInputView(false)
            if !isFirstResponder, !BrowserPanel.shared.hasFocus,
               window?.rootViewController?.presentedViewController == nil {
                _ = becomeFirstResponder()
            }
        } else if (payload.keepSelectionResponder ?? false) || selStartUtf16 < selEndUtf16 || !payload.editable {
            // Selection-only mode: keep UIKit first responder with an empty 0pt inputView
            // so Apple's official grabber handles, loupe, and Copy/Paste menu stay active
            // without popping up the software keyboard.
            setUseEmptyInputView(true)
            if !isFirstResponder, !BrowserPanel.shared.hasFocus,
               window?.rootViewController?.presentedViewController == nil {
                _ = becomeFirstResponder()
            }
        } else if isFirstResponder && !isTextInteractionActive {
            setUseEmptyInputView(false)
            _ = resignFirstResponder()
        }
    }

    func clearSyncedSnapshot() {
        let hadDoc = hasSyncedDocument
        hasSyncedDocument = false
        syncedWidgetId = 0
        isEditableField = true
        isMultilineField = false
        fieldRect = .zero
        overlayRects = []
        docBaseChar = 0
        docTotalChars = 0
        docText = ""
        docUtf16Count = 0
        selStartUtf16 = 0
        selEndUtf16 = 0
        syncedRows = []
        pendingLocalEdit = false
        absorbedTouches.removeAll()
        if hadDoc {
            isApplyingRustSync = true
            inputDelegate?.selectionWillChange(self)
            inputDelegate?.selectionDidChange(self)
            isApplyingRustSync = false
        }
        if useEmptyInputView {
            useEmptyInputView = false
            if isFirstResponder {
                _ = resignFirstResponder()
            }
        }
        setAutocorrectEnabled(false)
    }

    private func makeBarItem(
        title: String,
        systemImage: String,
        action: Selector
    ) -> UIBarButtonItem {
        let item: UIBarButtonItem
        if let image = UIImage(systemName: systemImage) {
            item = UIBarButtonItem(image: image, style: .plain, target: self, action: action)
            item.accessibilityLabel = title
        } else {
            item = UIBarButtonItem(title: title, style: .plain, target: self, action: action)
        }
        return item
    }

    private func configureInputBar() {
        let undo = makeBarItem(title: "Undo", systemImage: "arrow.uturn.backward", action: #selector(handleUndoAction))
        let redo = makeBarItem(title: "Redo", systemImage: "arrow.uturn.forward", action: #selector(handleRedoAction))
        let selectAllItem = makeBarItem(title: "Select All", systemImage: "selection.pin.in.out", action: #selector(handleSelectAllAction))
        let cutItem = makeBarItem(title: "Cut", systemImage: "scissors", action: #selector(handleCutAction))
        let copyItem = makeBarItem(title: "Copy", systemImage: "doc.on.doc", action: #selector(handleCopyAction))
        let pasteItem = makeBarItem(title: "Paste", systemImage: "doc.on.clipboard", action: #selector(handlePasteAction))
        let dismissItem = makeBarItem(title: "Hide Keyboard", systemImage: "keyboard.chevron.compact.down", action: #selector(handleDismissKeyboardAction))

        if UIDevice.current.userInterfaceIdiom == .pad {
            ipadLeadingGroups = [
                UIBarButtonItemGroup(barButtonItems: [undo, redo], representativeItem: nil),
            ]
            ipadTrailingGroups = [
                UIBarButtonItemGroup(
                    barButtonItems: [selectAllItem, cutItem, copyItem, pasteItem, dismissItem],
                    representativeItem: nil
                ),
            ]
            inputAssistantItem.leadingBarButtonGroups = hideNativeAccessory ? [] : ipadLeadingGroups
            inputAssistantItem.trailingBarButtonGroups = hideNativeAccessory ? [] : ipadTrailingGroups
            accessoryToolbar = nil
        } else {
            let toolbar = UIToolbar(frame: CGRect(x: 0, y: 0, width: UIScreen.main.bounds.width, height: 44))
            toolbar.barStyle = .default
            toolbar.isTranslucent = true
            let flex = { UIBarButtonItem(barButtonSystemItem: .flexibleSpace, target: nil, action: nil) }
            toolbar.items = [
                undo,
                flex(),
                redo,
                flex(),
                selectAllItem,
                flex(),
                cutItem,
                flex(),
                copyItem,
                flex(),
                pasteItem,
                flex(),
                dismissItem,
            ]
            toolbar.sizeToFit()
            accessoryToolbar = toolbar
        }
    }

    @objc private func handleUndoAction() {
        bridge?.enqueueSimpleAction("A:undo")
    }

    @objc private func handleRedoAction() {
        bridge?.enqueueSimpleAction("A:redo")
    }

    @objc private func handleSelectAllAction() {
        bridge?.enqueueSimpleAction("A:select_all")
    }

    @objc private func handleCutAction() {
        bridge?.enqueueSimpleAction("A:cut")
    }

    @objc private func handleCopyAction() {
        bridge?.enqueueSimpleAction("A:copy")
    }

    @objc private func handlePasteAction() {
        bridge?.enqueuePaste(shift: false)
    }

    @objc private func handleDismissKeyboardAction() {
        bridge?.dismissKeyboardFromBar()
    }

    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
        if hasSyncedDocument {
            let hasSel = selStartUtf16 < selEndUtf16
            if action == #selector(UIResponderStandardEditActions.copy(_:)) {
                return hasSel
            }
            if action == #selector(UIResponderStandardEditActions.cut(_:))
                || action == #selector(UIResponderStandardEditActions.delete(_:))
            {
                return isEditableField && hasSel
            }
            if action == #selector(UIResponderStandardEditActions.paste(_:)) {
                return isEditableField && (UIPasteboard.general.hasStrings || UIPasteboard.general.hasURLs)
            }
            if action == #selector(UIResponderStandardEditActions.select(_:)) {
                return !hasSel && docUtf16Count > 0
            }
            if action == #selector(UIResponderStandardEditActions.selectAll(_:)) {
                let fullSelected = docBaseChar == 0 && docTotalChars > 0
                    && selStartUtf16 == 0 && selEndUtf16 == docUtf16Count
                return docTotalChars > 0 && !fullSelected
            }
            return false
        }
        if bridge?.canPerformEditAction(action) == true {
            return true
        }
        return super.canPerformAction(action, withSender: sender)
    }

    override func copy(_ sender: Any?) {
        bridge?.enqueueSimpleAction("A:copy")
    }

    override func cut(_ sender: Any?) {
        guard !hasSyncedDocument || isEditableField else { return }
        bridge?.enqueueSimpleAction("A:cut")
    }

    override func paste(_ sender: Any?) {
        guard !hasSyncedDocument || isEditableField else { return }
        bridge?.enqueuePaste(shift: false)
    }

    override func delete(_ sender: Any?) {
        guard !hasSyncedDocument || isEditableField else { return }
        bridge?.enqueueBackspace(count: 1)
    }

    override func select(_ sender: Any?) {
        guard hasSyncedDocument, docUtf16Count > 0 else { return }
        let pos = RustudioIosTextPosition(offset: selStartUtf16)
        let fwd = UITextDirection(rawValue: UITextStorageDirection.forward.rawValue)
        let bwd = UITextDirection(rawValue: UITextStorageDirection.backward.rawValue)
        if let wordRange = tokenizer.rangeEnclosingPosition(pos, with: .word, inDirection: fwd)
            ?? tokenizer.rangeEnclosingPosition(pos, with: .word, inDirection: bwd)
        {
            inputDelegate?.selectionWillChange(self)
            selectedTextRange = wordRange
            inputDelegate?.selectionDidChange(self)
        } else {
            guard let range = characterRange(byExtending: pos, in: .right) else { return }
            inputDelegate?.selectionWillChange(self)
            selectedTextRange = range
            inputDelegate?.selectionDidChange(self)
        }
    }

    override func selectAll(_ sender: Any?) {
        bridge?.enqueueSimpleAction("A:select_all")
    }

    // Fallback virtual document when no egui TextEdit snapshot is active (e.g. Play-mode
    // Roblox TextBox): " " + markedText + " " keeps Backspace and Spacebar floating cursor alive.
    private var activeDocument: String {
        if hasSyncedDocument {
            return docText
        }
        return " " + markedText + " "
    }

    private var docUtf16Length: Int {
        if hasSyncedDocument {
            return docUtf16Count
        }
        return 2 + markedText.utf16.count
    }

    private var defaultCaretOffset: Int {
        if hasSyncedDocument {
            return selEndUtf16
        }
        return 1 + markedText.utf16.count
    }

    private func clampOffset(_ offset: Int) -> Int {
        max(0, min(docUtf16Length, offset))
    }

    private func utf16ToScalarOffset(_ utf16Offset: Int, in str: String) -> Int {
        let clamped = max(0, min(str.utf16.count, utf16Offset))
        let u16Idx = str.utf16.index(str.utf16.startIndex, offsetBy: clamped)
        if let scalarIdx = u16Idx.samePosition(in: str.unicodeScalars) {
            return str.unicodeScalars.distance(from: str.unicodeScalars.startIndex, to: scalarIdx)
        }
        if clamped > 0 {
            let prevIdx = str.utf16.index(before: u16Idx)
            if let scalarIdx = prevIdx.samePosition(in: str.unicodeScalars) {
                return str.unicodeScalars.distance(from: str.unicodeScalars.startIndex, to: scalarIdx)
            }
        }
        return str.unicodeScalars.count
    }

    private func applyLocalDocumentEdit(startUtf16: Int, endUtf16: Int, replacement: String) {
        guard hasSyncedDocument, isEditableField else { return }
        scriptTaps = ScriptTapSequence()
        let lo = clampOffset(min(startUtf16, endUtf16))
        let hi = clampOffset(max(startUtf16, endUtf16))
        let utf16 = docText.utf16
        guard let sIdx = utf16.index(utf16.startIndex, offsetBy: lo, limitedBy: utf16.endIndex),
              let eIdx = utf16.index(utf16.startIndex, offsetBy: hi, limitedBy: utf16.endIndex),
              let prefix = String(utf16[..<sIdx]),
              let removed = String(utf16[sIdx..<eIdx]),
              let suffix = String(utf16[eIdx...])
        else { return }
        docText = prefix + replacement + suffix
        docUtf16Count = docText.utf16.count
        docTotalChars = max(0, docTotalChars - removed.unicodeScalars.count + replacement.unicodeScalars.count)
        let nextCaret = lo + replacement.utf16.count
        selStartUtf16 = nextCaret
        selEndUtf16 = nextCaret
        pendingLocalEdit = true

        // Provisionally keep single-line row spans and glyph X positions in sync
        // for the 1-frame window before Rust sends the exact galley layout, so
        // UIKit's `caretRect(for:)` advances smoothly instead of clamping or
        // jumping onto the following line while typing.
        if !removed.contains("\n"), !replacement.contains("\n"),
           let rowIdx = rowIndex(forUtf16Offset: lo),
           hi <= syncedRows[rowIdx].endUtf16
        {
            let delta = replacement.utf16.count - (hi - lo)
            let row = syncedRows[rowIdx]
            let newEnd = max(row.startUtf16, row.endUtf16 + delta)
            let step: CGFloat
            if row.xOffsets.count >= 2 {
                step = max(4.0, (row.xOffsets.last! - row.xOffsets.first!) / CGFloat(row.xOffsets.count - 1))
            } else {
                step = max(6.0, row.rect.height * 0.55)
            }
            let localLo = max(0, min(max(0, row.xOffsets.count - 1), lo - row.startUtf16))
            let localHi = max(localLo, min(max(0, row.xOffsets.count - 1), hi - row.startUtf16))
            let loX = row.xForOffset(lo)
            let hiX = row.xForOffset(hi)
            let shiftX = CGFloat(replacement.utf16.count) * step - (hiX - loX)
            var nextX: [CGFloat] = []
            nextX.reserveCapacity(newEnd - row.startUtf16 + 1)
            if !row.xOffsets.isEmpty {
                for i in 0...localLo {
                    nextX.append(row.xOffsets[i])
                }
            } else {
                nextX.append(row.rect.minX)
            }
            let insCount = replacement.utf16.count
            if insCount > 0 {
                for k in 1...insCount {
                    nextX.append(loX + CGFloat(k) * step)
                }
            }
            if localHi + 1 < row.xOffsets.count {
                for i in (localHi + 1)..<row.xOffsets.count {
                    nextX.append(row.xOffsets[i] + shiftX)
                }
            }
            let newW = max(0.0, (nextX.last ?? row.rect.minX) - row.rect.minX)
            syncedRows[rowIdx] = SyncedTextRow(
                rect: CGRect(x: row.rect.minX, y: row.rect.minY, width: newW, height: row.rect.height),
                startUtf16: row.startUtf16,
                endUtf16: newEnd,
                endsWithNewline: row.endsWithNewline,
                xOffsets: nextX
            )
            if delta != 0 && rowIdx + 1 < syncedRows.count {
                for j in (rowIdx + 1)..<syncedRows.count {
                    let r = syncedRows[j]
                    syncedRows[j] = SyncedTextRow(
                        rect: r.rect,
                        startUtf16: max(0, r.startUtf16 + delta),
                        endUtf16: max(0, r.endUtf16 + delta),
                        endsWithNewline: r.endsWithNewline,
                        xOffsets: r.xOffsets
                    )
                }
            }
        }
    }

    private func applyLocalBackspace(scalarCount: Int) {
        guard hasSyncedDocument, isEditableField, scalarCount > 0 else { return }
        if selStartUtf16 < selEndUtf16 {
            applyLocalDocumentEdit(startUtf16: selStartUtf16, endUtf16: selEndUtf16, replacement: "")
            return
        }
        guard selStartUtf16 > 0 else { return }
        let utf16 = docText.utf16
        guard let endU16 = utf16.index(utf16.startIndex, offsetBy: clampOffset(selStartUtf16), limitedBy: utf16.endIndex),
              var scalarIdx = endU16.samePosition(in: docText.unicodeScalars)
        else { return }
        var remaining = scalarCount
        while remaining > 0 && scalarIdx > docText.unicodeScalars.startIndex {
            scalarIdx = docText.unicodeScalars.index(before: scalarIdx)
            remaining -= 1
        }
        let startOffset = utf16.distance(from: utf16.startIndex, to: scalarIdx)
        applyLocalDocumentEdit(startUtf16: startOffset, endUtf16: selStartUtf16, replacement: "")
    }

    private func flushMarkedTextToBackspace() {
        let count = markedText.unicodeScalars.count
        markedText = ""
        if count > 0 {
            bridge?.enqueueBackspace(count: count)
            applyLocalBackspace(scalarCount: count)
        }
    }

    // MARK: - UIKeyInput

    var hasText: Bool {
        if hasSyncedDocument {
            return docTotalChars > 0
        }
        return true
    }

    func insertText(_ text: String) {
        if hasSyncedDocument && !isEditableField { return }
        flushMarkedTextToBackspace()
        guard !text.isEmpty else { return }
        let normalized = text
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
            .replacingOccurrences(of: "\u{3}", with: "\n")
        let parts = normalized.split(separator: "\n", omittingEmptySubsequences: false)
        for (idx, part) in parts.enumerated() {
            if !part.isEmpty {
                let s = String(part)
                bridge?.enqueueTextInput(s)
                applyLocalDocumentEdit(startUtf16: selStartUtf16, endUtf16: selEndUtf16, replacement: s)
            }
            if idx + 1 < parts.count {
                pendingLocalEdit = true
                bridge?.enqueueKeyTap(usage: 0x28, mods: 0)
            }
        }
        if isFirstResponder && hasSyncedDocument {
            refreshSelectionDisplay(resetBlink: true)
        }
    }

    func deleteBackward() {
        if hasSyncedDocument && !isEditableField { return }
        if !markedText.isEmpty {
            let removed = markedText.removeLast()
            let count = max(1, removed.unicodeScalars.count)
            bridge?.enqueueBackspace(count: count)
            applyLocalBackspace(scalarCount: count)
        } else {
            bridge?.enqueueBackspace(count: 1)
            applyLocalBackspace(scalarCount: 1)
        }
        if isFirstResponder && hasSyncedDocument {
            refreshSelectionDisplay(resetBlink: true)
        }
    }

    // MARK: - UITextInput

    var beginningOfDocument: UITextPosition {
        RustudioIosTextPosition(offset: 0)
    }

    var endOfDocument: UITextPosition {
        RustudioIosTextPosition(offset: docUtf16Length)
    }

    var selectedTextRange: UITextRange? {
        get {
            if hasSyncedDocument {
                return RustudioIosTextRange(start: selStartUtf16, end: selEndUtf16)
            }
            let pos = defaultCaretOffset
            return RustudioIosTextRange(start: pos, end: pos)
        }
        set {
            guard hasSyncedDocument else { return }
            guard let r = newValue as? RustudioIosTextRange else { return }
            let lo = clampOffset(r.startPos.offset)
            let hi = clampOffset(r.endPos.offset)
            if lo == selStartUtf16 && hi == selEndUtf16 {
                return
            }
            selStartUtf16 = lo
            selEndUtf16 = hi
            if !isApplyingRustSync {
                lastLocalSelectionAt = Date()
                let loChar = docBaseChar + utf16ToScalarOffset(lo, in: docText)
                let hiChar = docBaseChar + utf16ToScalarOffset(hi, in: docText)
                bridge?.enqueueSelectionRange(widgetId: syncedWidgetId, startChar: loChar, endChar: hiChar)
            }
        }
    }

    var markedTextRange: UITextRange? {
        guard !markedText.isEmpty else { return nil }
        if hasSyncedDocument {
            let end = clampOffset(selEndUtf16)
            let start = max(0, end - markedText.utf16.count)
            return RustudioIosTextRange(start: start, end: end)
        }
        return RustudioIosTextRange(start: 1, end: 1 + markedText.utf16.count)
    }

    var tokenizer: UITextInputTokenizer {
        inputTokenizerStorage
    }

    func text(in range: UITextRange) -> String? {
        guard let r = range as? RustudioIosTextRange else { return nil }
        let doc = activeDocument
        let utf16 = doc.utf16
        let start = clampOffset(r.startPos.offset)
        let end = clampOffset(r.endPos.offset)
        guard start <= end,
              let sIdx = utf16.index(utf16.startIndex, offsetBy: start, limitedBy: utf16.endIndex),
              let eIdx = utf16.index(utf16.startIndex, offsetBy: end, limitedBy: utf16.endIndex)
        else { return "" }
        return String(utf16[sIdx..<eIdx])
    }

    func replace(_ range: UITextRange, withText text: String) {
        if hasSyncedDocument {
            guard isEditableField, let r = range as? RustudioIosTextRange else { return }
            flushMarkedTextToBackspace()
            let lo = clampOffset(r.startPos.offset)
            let hi = clampOffset(r.endPos.offset)
            let loChar = docBaseChar + utf16ToScalarOffset(lo, in: docText)
            let hiChar = docBaseChar + utf16ToScalarOffset(hi, in: docText)
            let normalized = text
                .replacingOccurrences(of: "\r\n", with: "\n")
                .replacingOccurrences(of: "\r", with: "\n")
            bridge?.enqueueReplaceRange(
                widgetId: syncedWidgetId,
                startChar: loChar,
                endChar: hiChar,
                text: normalized
            )
            applyLocalDocumentEdit(startUtf16: lo, endUtf16: hi, replacement: normalized)
            return
        }
        insertText(text)
    }

    func setMarkedText(_ markedText: String?, selectedRange: NSRange) {
        if hasSyncedDocument && !isEditableField { return }
        let next = markedText ?? ""
        flushMarkedTextToBackspace()
        self.markedText = next
        if !next.isEmpty {
            bridge?.enqueueTextInput(next)
            applyLocalDocumentEdit(startUtf16: selStartUtf16, endUtf16: selEndUtf16, replacement: next)
        }
    }

    func unmarkText() {
        markedText = ""
    }

    func textRange(from fromPosition: UITextPosition, to toPosition: UITextPosition) -> UITextRange? {
        guard let a = fromPosition as? RustudioIosTextPosition,
              let b = toPosition as? RustudioIosTextPosition
        else { return nil }
        return RustudioIosTextRange(start: clampOffset(a.offset), end: clampOffset(b.offset))
    }

    func position(from position: UITextPosition, offset: Int) -> UITextPosition? {
        guard let p = position as? RustudioIosTextPosition else { return nil }
        let target = p.offset + offset
        guard target >= 0 && target <= docUtf16Length else { return nil }
        return RustudioIosTextPosition(offset: target)
    }

    func position(from position: UITextPosition, in direction: UITextLayoutDirection, offset: Int) -> UITextPosition? {
        guard let p = position as? RustudioIosTextPosition else { return nil }
        if hasSyncedDocument && !syncedRows.isEmpty && (direction == .up || direction == .down) {
            let caret = caretRect(for: p)
            let rowStep = max(caret.height, 16.0)
            let dy = (direction == .up ? -rowStep : rowStep) * CGFloat(offset)
            let targetPt = CGPoint(x: caret.midX, y: caret.midY + dy)
            return closestPosition(to: targetPt)
        }
        let delta: Int
        switch direction {
        case .left, .up:
            delta = -offset
        case .right, .down:
            delta = offset
        @unknown default:
            delta = offset
        }
        return self.position(from: position, offset: delta)
    }

    func compare(_ position: UITextPosition, to other: UITextPosition) -> ComparisonResult {
        guard let a = position as? RustudioIosTextPosition,
              let b = other as? RustudioIosTextPosition
        else { return .orderedSame }
        if a.offset < b.offset { return .orderedAscending }
        if a.offset > b.offset { return .orderedDescending }
        return .orderedSame
    }

    func offset(from: UITextPosition, to toPosition: UITextPosition) -> Int {
        guard let a = from as? RustudioIosTextPosition,
              let b = toPosition as? RustudioIosTextPosition
        else { return 0 }
        return b.offset - a.offset
    }

    func position(within range: UITextRange, farthestIn direction: UITextLayoutDirection) -> UITextPosition? {
        guard let r = range as? RustudioIosTextRange else { return nil }
        switch direction {
        case .left, .up:
            return r.startPos
        case .right, .down:
            return r.endPos
        @unknown default:
            return r.endPos
        }
    }

    func characterRange(byExtending position: UITextPosition, in direction: UITextLayoutDirection) -> UITextRange? {
        guard let p = position as? RustudioIosTextPosition else { return nil }
        let backwards = direction == .left || direction == .up
        guard let range = adjacentCharacter(in: activeDocument, at: clampOffset(p.offset), backwards: backwards)
        else { return nil }
        return RustudioIosTextRange(start: range.lowerBound, end: range.upperBound)
    }

    func baseWritingDirection(for position: UITextPosition, in direction: UITextStorageDirection) -> NSWritingDirection {
        .leftToRight
    }

    func setBaseWritingDirection(_ writingDirection: NSWritingDirection, for range: UITextRange) {}

    private func rowIndex(forUtf16Offset offset: Int) -> Int? {
        guard !syncedRows.isEmpty else { return nil }
        // Binary search for the row whose [startUtf16, endUtf16] contains `offset`.
        var lo = 0
        var hi = syncedRows.count - 1
        while lo <= hi {
            let mid = (lo + hi) / 2
            let row = syncedRows[mid]
            if offset < row.startUtf16 {
                if mid == 0 { return 0 }
                hi = mid - 1
            } else if offset > row.endUtf16 {
                if mid + 1 >= syncedRows.count { return syncedRows.count - 1 }
                lo = mid + 1
            } else {
                return mid
            }
        }
        return min(max(0, lo), syncedRows.count - 1)
    }

    func firstRect(for range: UITextRange) -> CGRect {
        if hasSyncedDocument, let r = range as? RustudioIosTextRange {
            let rects = selectionRects(for: r)
            if let first = rects.first, !first.rect.isEmpty {
                return first.rect
            }
            return caretRect(for: r.startPos)
        }
        return CGRect(x: bounds.midX, y: bounds.midY, width: 2, height: 20)
    }

    func caretRect(for position: UITextPosition) -> CGRect {
        if hasSyncedDocument, let p = position as? RustudioIosTextPosition {
            let off = clampOffset(p.offset)
            if let idx = rowIndex(forUtf16Offset: off) {
                let row = syncedRows[idx]
                let x = row.xForOffset(off)
                let h = max(row.rect.height, 14.0)
                let clampedY = max(fieldRect.minY, min(fieldRect.maxY - h, row.rect.minY))
                let clampedX = max(fieldRect.minX, min(fieldRect.maxX - 2.0, x))
                return CGRect(x: clampedX, y: clampedY, width: 2.0, height: h)
            }
            if !fieldRect.isEmpty {
                return CGRect(x: fieldRect.minX + 2.0, y: fieldRect.minY + 2.0, width: 2.0, height: min(20.0, fieldRect.height))
            }
        }
        return CGRect(x: bounds.midX, y: bounds.midY, width: 2, height: 20)
    }

    func selectionRects(for range: UITextRange) -> [UITextSelectionRect] {
        guard hasSyncedDocument, let r = range as? RustudioIosTextRange, !syncedRows.isEmpty else {
            return []
        }
        let lo = clampOffset(r.startPos.offset)
        let hi = clampOffset(r.endPos.offset)
        guard lo < hi else { return [] }

        var out: [UITextSelectionRect] = []
        for row in syncedRows {
            let rowSpanEnd = row.endUtf16 + (row.endsWithNewline ? 1 : 0)
            if hi < row.startUtf16 || lo > rowSpanEnd {
                continue
            }
            if hi == row.startUtf16 && row.startUtf16 > lo {
                continue
            }
            let c0 = max(lo, row.startUtf16)
            let c1 = min(hi, row.endUtf16)
            let x0 = row.xForOffset(c0)
            var x1 = row.xForOffset(c1)
            if hi > row.endUtf16 && row.endsWithNewline {
                x1 = max(x1 + 6.0, x0 + 6.0)
            }
            let rawRect = CGRect(
                x: min(x0, x1),
                y: row.rect.minY,
                width: max(2.0, abs(x1 - x0)),
                height: max(row.rect.height, 14.0)
            )
            let clipped = fieldRect.isEmpty ? rawRect : rawRect.intersection(fieldRect)
            guard !clipped.isNull && clipped.width > 0 && clipped.height > 0 else {
                continue
            }
            let containsStart = lo >= row.startUtf16 && lo <= rowSpanEnd
            let containsEnd = hi >= row.startUtf16 && hi <= rowSpanEnd
            out.append(
                RustudioIosTextSelectionRect(
                    rect: clipped,
                    containsStart: containsStart,
                    containsEnd: containsEnd
                )
            )
        }
        return out
    }

    func closestPosition(to point: CGPoint) -> UITextPosition? {
        if hasSyncedDocument, let row = syncedRows.closestRow(to: point) {
            let off = clampOffset(row.closestOffset(toX: point.x))
            return RustudioIosTextPosition(offset: off)
        }
        return RustudioIosTextPosition(offset: defaultCaretOffset)
    }

    func closestPosition(to point: CGPoint, within range: UITextRange) -> UITextPosition? {
        guard let r = range as? RustudioIosTextRange else { return range.end }
        guard let pos = closestPosition(to: point) as? RustudioIosTextPosition else { return r.endPos }
        let clamped = max(r.startPos.offset, min(r.endPos.offset, pos.offset))
        return RustudioIosTextPosition(offset: clamped)
    }

    func characterRange(at point: CGPoint) -> UITextRange? {
        guard hasSyncedDocument else { return selectedTextRange }
        guard let range = syncedRows.closestRow(to: point)?.characterRange(atX: point.x, in: docText)
        else { return nil }
        return RustudioIosTextRange(start: range.lowerBound, end: range.upperBound)
    }

    func textStyling(at position: UITextPosition, in direction: UITextStorageDirection) -> [NSAttributedString.Key: Any]? {
        let size: CGFloat
        if hasSyncedDocument, let first = syncedRows.first {
            size = max(11.0, min(28.0, first.rect.height * 0.78))
        } else {
            size = 14.0
        }
        let font = isMultilineField
            ? UIFont.monospacedSystemFont(ofSize: size, weight: .regular)
            : UIFont.systemFont(ofSize: size)
        return [.font: font]
    }

    // MARK: - Spacebar Trackpad Floating Cursor

    func beginFloatingCursor(at point: CGPoint) {
        guard point.x.isFinite && point.y.isFinite else { return }
        floatingLastPoint = point
        floatingAccumX = 0
        floatingAccumY = 0
        floatingHaptic.prepare()
    }

    func updateFloatingCursor(at point: CGPoint) {
        guard point.x.isFinite && point.y.isFinite else { return }
        guard let last = floatingLastPoint else {
            floatingLastPoint = point
            return
        }
        floatingLastPoint = point
        floatingAccumX += point.x - last.x
        floatingAccumY += point.y - last.y

        let stepX: CGFloat = 11.0
        let stepY: CGFloat = 20.0
        var moved = false

        var hSteps = 0
        while floatingAccumX >= stepX && hSteps < 8 {
            floatingAccumX -= stepX
            bridge?.enqueueKeyTap(usage: 0x4F, mods: 0) // ArrowRight
            moved = true
            hSteps += 1
        }
        while floatingAccumX <= -stepX && hSteps < 8 {
            floatingAccumX += stepX
            bridge?.enqueueKeyTap(usage: 0x50, mods: 0) // ArrowLeft
            moved = true
            hSteps += 1
        }

        var vSteps = 0
        while floatingAccumY >= stepY && vSteps < 8 {
            floatingAccumY -= stepY
            bridge?.enqueueKeyTap(usage: 0x51, mods: 0) // ArrowDown
            moved = true
            vSteps += 1
        }
        while floatingAccumY <= -stepY && vSteps < 8 {
            floatingAccumY += stepY
            bridge?.enqueueKeyTap(usage: 0x52, mods: 0) // ArrowUp
            moved = true
            vSteps += 1
        }

        if moved {
            floatingHaptic.selectionChanged()
        }
    }

    func endFloatingCursor() {
        floatingLastPoint = nil
        floatingAccumX = 0
        floatingAccumY = 0
    }
}

/// Native UIKit/AVFoundation bridge called from Rust (`crates/rustudio-core/src/ios_ffi.rs`).
private final class RustudioIosBridge: NSObject {
    static let shared = RustudioIosBridge()

    private let lock = NSLock()
    private var cachedSafeInsets: (Float, Float, Float, Float) = (0, 0, 0, 0)
    private var cachedIsIpad: Bool?
    private var imeHeightDp: Float = 0.0
    private var imeWasVisible = false
    private var inputBlurred = false
    private var textTraitsInstalled = false
    private var windowInputHooksInstalled = false
    private var editActionHooksInstalled = false
    private var responderHooksInstalled = false
    private var pointerHooksInstalled = false
    private var pointerLockHooksInstalled = false
    private var pointerLockedWanted = false
    private var lastMousePos = CGPoint.zero
    private var lastScrollTranslation = CGPoint.zero
    private weak var attachedMouse: GCMouse?
    private var openUrlHookInstalled = false
    private var exceptionHandlerInstalled = false
    private var isRedirectingFirstResponder = false
    private var isReloadingTextTraits = false
    private var nativeAccessoryHidden = false
    private var keyboardAutocorrect = false
    private var textInputView: RustudioIosTextInputView?
    private var hardwareKeyboardConnected = false
    private var sawHardwareKey = false
    private var modifierMask: UInt32 = 0
    private var heldModifierUsages = Set<Int>()
    private var heldKeyUsages = Set<Int>()
    private var pendingInputEvents: [String] = []
    private var inputWakeCb: (@convention(c) () -> Void)?
    private var thermalCb: (@convention(c) (Int32, Bool) -> Void)?
    private var exportCb: (@convention(c) (UnsafePointer<CChar>, Int32, UnsafePointer<CChar>?) -> Void)?
    private var lastMemoryWarning: Date?
    private var pendingMemoryWarningTrim: Bool = false
    private var pendingOpenPaths: [String] = []
    private var pendingLaunchURL: URL?
    private var lastHandledOpenURLPath: String?
    private var lastHandledOpenURLAt: Date?
    private var activeScopedURLs: [URL] = []
    private var activePickerDelegate: DocumentPickerCoordinator?
    private var activeExportPickerDelegate: DocumentPickerCoordinator?
    private var pickSequence: UInt64 = 0
    private var backgroundTaskId: UIBackgroundTaskIdentifier = .invalid

    func install() {
        // Keep `RustudioAppDelegate` and `RustudioSceneDelegate` linked and
        // registered with the ObjC runtime before `winit` calls `UIApplicationMain`.
        _ = RustudioAppDelegate.self
        _ = RustudioSceneDelegate.self
        installUncaughtExceptionHandlerIfNeeded()
        // Create `Documents/` and `Documents/Logs/` immediately before touching
        // UIKit, Audio, or GameController so Files.app and early crash reports
        // always have a writable directory even if startup fails early.
        ensureDocumentsDir()
        if Thread.isMainThread {
            let pad = UIDevice.current.userInterfaceIdiom == .pad
            lock.lock()
            cachedIsIpad = pad
            lock.unlock()
        }
        configureAudioSession()
        installObservers()
        scanInbox()
        // Defer `UIApplication.shared` and GameController device checks until
        // `UIApplicationMain` has initialized the main run loop and UIKit.
        DispatchQueue.main.async {
            self.installAppDelegateOpenURLHookIfNeeded()
            let hwKb = GCKeyboard.coalesced != nil
            self.lock.lock()
            self.hardwareKeyboardConnected = hwKb
            self.lock.unlock()
            if let current = GCMouse.current {
                self.attachHardwareMouse(current)
            }
        }
    }

    private func installUncaughtExceptionHandlerIfNeeded() {
        lock.lock()
        guard !exceptionHandlerInstalled else {
            lock.unlock()
            return
        }
        exceptionHandlerInstalled = true
        lock.unlock()
        gPreviousObjCExceptionHandler = NSGetUncaughtExceptionHandler()
        NSSetUncaughtExceptionHandler(rustudioUncaughtObjCExceptionHandler)
    }

    func setObjcExceptionCallback(_ cb: ObjcExceptionCallback?) {
        gObjcExceptionCb = cb
    }

    func recordUncaughtException(name: String, reason: String, stack: String) {
        NSLog("[RustudioIosBridge] Uncaught NSException %@: %@\n%@", name, reason, stack)
        if let cb = gObjcExceptionCb {
            name.withCString { namePtr in
                reason.withCString { reasonPtr in
                    stack.withCString { stackPtr in
                        cb(namePtr, reasonPtr, stackPtr)
                    }
                }
            }
            return
        }
        writeFallbackExceptionCrashReport(name: name, reason: reason, stack: stack)
    }

    private func writeFallbackExceptionCrashReport(name: String, reason: String, stack: String) {
        let fm = FileManager.default
        guard let caches = fm.urls(for: .cachesDirectory, in: .userDomainMask).first else {
            return
        }
        let crashDir = caches
            .appendingPathComponent("rustudio", isDirectory: true)
            .appendingPathComponent("crash", isDirectory: true)
        try? fm.createDirectory(at: crashDir, withIntermediateDirectories: true)
        let df = DateFormatter()
        df.locale = Locale(identifier: "en_US_POSIX")
        df.dateFormat = "yyyyMMdd-HHmmss"
        let stamp = df.string(from: Date())
        let pid = ProcessInfo.processInfo.processIdentifier
        let path = crashDir.appendingPathComponent("\(stamp)-\(pid).txt")
        let summary = reason.isEmpty ? name : "\(name): \(reason)"
        let body = """
        rustudio crashed: fatal objc exception: \(summary)

        rustudio (ios pre-init) crashed: objc exception
        pid \(pid)

        NSException: \(name)
        reason: \(reason)

        callStackSymbols:
        \(stack)
        """
        try? body.write(to: path, atomically: true, encoding: .utf8)
        if let docs = fm.urls(for: .documentDirectory, in: .userDomainMask).first {
            let logsDir = docs.appendingPathComponent("Logs", isDirectory: true)
            try? fm.createDirectory(at: logsDir, withIntermediateDirectories: true)
            let visiblePath = logsDir.appendingPathComponent("crash-\(stamp)-\(pid).txt")
            try? body.write(to: visiblePath, atomically: true, encoding: .utf8)
        }
    }

    func isIpad() -> Bool {
        lock.lock()
        if let cached = cachedIsIpad {
            lock.unlock()
            return cached
        }
        lock.unlock()
        if Thread.isMainThread {
            let pad = UIDevice.current.userInterfaceIdiom == .pad
            lock.lock()
            cachedIsIpad = pad
            lock.unlock()
            return pad
        }
        // Never call DispatchQueue.main.sync here: the main thread may be
        // blocked joining a worker thread (such as `ios-shader` during startup).
        var size = 0
        sysctlbyname("hw.machine", nil, &size, nil, 0)
        if size > 0 {
            var buf = [CChar](repeating: 0, count: size)
            if sysctlbyname("hw.machine", &buf, &size, nil, 0) == 0 {
                return String(cString: buf).hasPrefix("iPad")
            }
        }
        return false
    }

    private func ensureDocumentsDir() {
        let fm = FileManager.default
        if let docs = fm.urls(for: .documentDirectory, in: .userDomainMask).first {
            try? fm.createDirectory(at: docs, withIntermediateDirectories: true)
            // iOS Files hides an app's "On My iPhone/iPad > Rustudio" folder while
            // `Documents/` is empty. Pre-create user-facing subfolders so the
            // Rustudio folder appears in Files immediately on first launch.
            for folder in ["Projects", "Screenshots", "Addons", "Plugins", "AutoSaves", "Logs"] {
                try? fm.createDirectory(
                    at: docs.appendingPathComponent(folder, isDirectory: true),
                    withIntermediateDirectories: true
                )
            }
        }
        pruneStaleExportDirs()
    }

    private func pruneStaleExportDirs() {
        let fm = FileManager.default
        let tmp = fm.temporaryDirectory
        guard let items = try? fm.contentsOfDirectory(
            at: tmp,
            includingPropertiesForKeys: [.contentModificationDateKey],
            options: []
        ) else { return }
        let cutoff = Date().addingTimeInterval(-3600.0)
        for item in items where item.lastPathComponent.hasPrefix("rustudio_export_") {
            let mtime = (try? item.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate)
                ?? .distantPast
            if mtime < cutoff {
                try? fm.removeItem(at: item)
            }
        }
    }

    /// Active microphone capture leases: only while > 0 does the session record
    /// (iOS shows its orange dot for a recording session).
    private var recordingCount = 0
    private var isAskingMicPermission = false
    private let audioSessionLock = NSLock()

    private func configureAudioSession() {
        audioSessionLock.lock()
        defer { audioSessionLock.unlock() }
        let session = AVAudioSession.sharedInstance()
        lock.lock()
        let isRecording = self.recordingCount > 0
        lock.unlock()
        if isRecording {
            try? session.setCategory(
                .playAndRecord,
                mode: .default,
                options: [.mixWithOthers, .defaultToSpeaker, .allowBluetooth]
            )
        } else {
            try? session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
        }
        try? session.setActive(true)
    }

    /// 0 while the system asks, 1 granted, 2 refused.
    func useMicrophone(_ on: Bool) -> Int32 {
        let session = AVAudioSession.sharedInstance()
        if on {
            switch session.recordPermission {
            case .granted:
                break
            case .denied:
                return 2
            default:
                lock.lock()
                let shouldAsk = !isAskingMicPermission
                isAskingMicPermission = true
                lock.unlock()
                if shouldAsk {
                    session.requestRecordPermission { [weak self] _ in
                        guard let self = self else { return }
                        self.lock.lock()
                        self.isAskingMicPermission = false
                        self.lock.unlock()
                    }
                }
                return 0
            }
        }
        lock.lock()
        let wasRecording = recordingCount > 0
        if on {
            recordingCount += 1
        } else if recordingCount > 0 {
            recordingCount -= 1
        }
        let isChanged = wasRecording != (recordingCount > 0)
        lock.unlock()
        if isChanged {
            configureAudioSession()
        }
        return 1
    }

    private func installObservers() {
        let nc = NotificationCenter.default

        nc.addObserver(
            forName: AVAudioSession.interruptionNotification,
            object: nil,
            queue: .main
        ) { [weak self] note in
            guard
                let typeRaw = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt,
                let type = AVAudioSession.InterruptionType(rawValue: typeRaw),
                type == .ended
            else { return }
            self?.configureAudioSession()
        }

        nc.addObserver(
            forName: UIResponder.keyboardWillChangeFrameNotification,
            object: nil,
            queue: .main
        ) { [weak self] note in
            guard let self else { return }
            guard let rawEndFrame = note.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect else {
                return
            }
            let win = self.activeWindow()
            let endFrame = win?.convert(rawEndFrame, from: nil) ?? rawEndFrame
            let screenHeight = win?.bounds.height ?? UIScreen.main.bounds.height
            let visibleHeight = max(0.0, Float(screenHeight - endFrame.origin.y))
            self.lock.lock()
            let reloadingTraits = self.isReloadingTextTraits
            let wasVisible = self.imeWasVisible
            self.imeHeightDp = visibleHeight
            self.imeWasVisible = visibleHeight > 40.0
            if self.imeWasVisible {
                self.inputBlurred = false
            } else if wasVisible && !reloadingTraits {
                self.inputBlurred = true
            }
            self.lock.unlock()
        }

        nc.addObserver(
            forName: UIResponder.keyboardWillHideNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            guard let self else { return }
            self.lock.lock()
            if self.imeWasVisible && !self.isReloadingTextTraits {
                self.inputBlurred = true
            }
            if !self.isReloadingTextTraits {
                self.imeHeightDp = 0.0
                self.imeWasVisible = false
            }
            self.lock.unlock()
        }

        nc.addObserver(
            forName: UIApplication.didReceiveMemoryWarningNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            guard let self else { return }
            self.lock.lock()
            self.lastMemoryWarning = Date()
            self.pendingMemoryWarningTrim = true
            self.lock.unlock()
        }

        nc.addObserver(
            forName: UIApplication.didBecomeActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.onSceneDidBecomeActive()
        }

        nc.addObserver(
            forName: ProcessInfo.thermalStateDidChangeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.notifyThermalState()
        }

        nc.addObserver(
            forName: Notification.Name.NSProcessInfoPowerStateDidChange,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.notifyThermalState()
        }

        nc.addObserver(
            forName: NSNotification.Name.GCKeyboardDidConnect,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            guard let self else { return }
            self.lock.lock()
            self.hardwareKeyboardConnected = true
            self.lock.unlock()
            self.notifyInputWake()
        }

        nc.addObserver(
            forName: NSNotification.Name.GCKeyboardDidDisconnect,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            guard let self else { return }
            let connected = GCKeyboard.coalesced != nil
            self.lock.lock()
            self.hardwareKeyboardConnected = connected
            if !connected {
                self.sawHardwareKey = false
            }
            self.lock.unlock()
            self.notifyInputWake()
        }

        nc.addObserver(
            forName: NSNotification.Name.GCMouseDidConnect,
            object: nil,
            queue: .main
        ) { [weak self] note in
            if let mouse = note.object as? GCMouse {
                self?.attachHardwareMouse(mouse)
            } else if let current = GCMouse.current {
                self?.attachHardwareMouse(current)
            }
        }

        nc.addObserver(
            forName: NSNotification.Name.GCMouseDidDisconnect,
            object: nil,
            queue: .main
        ) { [weak self] note in
            guard let self else { return }
            if let mouse = note.object as? GCMouse, self.attachedMouse === mouse {
                self.attachedMouse = nil
            }
            if let current = GCMouse.current {
                self.attachHardwareMouse(current)
            }
        }

        nc.addObserver(
            forName: UIApplication.willResignActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.setPointerCapture(false)
            self?.releaseAllHardwareKeys()
        }

        // Request an iOS background execution window (~25-30s) when tabbing out
        // so live Team Create QUIC keepalives and PingBack replies stay alive
        // across short app switches instead of freezing the socket immediately.
        nc.addObserver(
            forName: UIApplication.didEnterBackgroundNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.beginBackgroundKeepAliveTask()
        }

        nc.addObserver(
            forName: UIApplication.willEnterForegroundNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.endBackgroundKeepAliveTask()
        }

        nc.addObserver(
            forName: UIApplication.didBecomeActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.endBackgroundKeepAliveTask()
        }
    }

    private func beginBackgroundKeepAliveTask() {
        guard Thread.isMainThread else {
            DispatchQueue.main.async { [weak self] in self?.beginBackgroundKeepAliveTask() }
            return
        }
        endBackgroundKeepAliveTask()
        let app = UIApplication.shared
        var taskId: UIBackgroundTaskIdentifier = .invalid
        taskId = app.beginBackgroundTask(withName: "RustudioNetworkKeepAlive") { [weak self] in
            if let self {
                self.lock.lock()
                let current = self.backgroundTaskId
                if current == taskId {
                    self.backgroundTaskId = .invalid
                }
                self.lock.unlock()
            }
            if taskId != .invalid {
                app.endBackgroundTask(taskId)
            }
        }
        lock.lock()
        backgroundTaskId = taskId
        lock.unlock()
    }

    private func endBackgroundKeepAliveTask() {
        lock.lock()
        let taskId = backgroundTaskId
        backgroundTaskId = .invalid
        lock.unlock()
        guard taskId != .invalid else { return }
        if Thread.isMainThread {
            UIApplication.shared.endBackgroundTask(taskId)
        } else {
            DispatchQueue.main.async {
                UIApplication.shared.endBackgroundTask(taskId)
            }
        }
    }

    /// Disables iOS autocorrect, auto-capitalization, spellcheck, smart quotes,
    /// smart dashes, and smart insert/delete on winit's `WinitView` so Luau
    /// scripts, identifiers, and chat inputs aren't mangled by the OS keyboard.
    func configureTextInputTraitsIfNeeded() {
        guard Thread.isMainThread else { return }
        installInputHooksIfNeeded()
        guard !textTraitsInstalled else { return }
        guard let root = activeWindow()?.rootViewController?.view else { return }
        textTraitsInstalled = true
        let cls: AnyClass = type(of: root)
        let noneImp = unsafeBitCast(iosTextTraitNone, to: IMP.self)
        let noImp = unsafeBitCast(iosTextTraitNo, to: IMP.self)
        class_replaceMethod(cls, Selector(("autocapitalizationType")), noneImp, "q@:")
        class_replaceMethod(cls, Selector(("autocorrectionType")), noImp, "q@:")
        class_replaceMethod(cls, Selector(("spellCheckingType")), noImp, "q@:")
        class_replaceMethod(cls, Selector(("smartQuotesType")), noImp, "q@:")
        class_replaceMethod(cls, Selector(("smartDashesType")), noImp, "q@:")
        class_replaceMethod(cls, Selector(("smartInsertDeleteType")), noImp, "q@:")
        if root.isFirstResponder {
            root.reloadInputViews()
        }
    }

    func setInputWakeCallback(_ cb: (@convention(c) () -> Void)?) {
        lock.lock()
        inputWakeCb = cb
        lock.unlock()
    }

    private func notifyInputWake() {
        lock.lock()
        let cb = inputWakeCb
        lock.unlock()
        cb?()
    }

    func setExportCallback(_ cb: (@convention(c) (UnsafePointer<CChar>, Int32, UnsafePointer<CChar>?) -> Void)?) {
        lock.lock()
        exportCb = cb
        lock.unlock()
    }

    /// Removes an export's staging folder and tells the editor how the export
    /// ended: only then is a place saved. The folder's name is the export's id.
    private func finishExport(stageDir: URL, outcome: ExportOutcome, detail: String? = nil) {
        try? FileManager.default.removeItem(at: stageDir)
        lock.lock()
        let cb = exportCb
        lock.unlock()
        guard let cb else { return }
        stageDir.lastPathComponent.withCString { id in
            if let detail {
                detail.withCString { cb(id, outcome.rawValue, $0) }
            } else {
                cb(id, outcome.rawValue, nil)
            }
        }
    }

    func setThermalCallback(_ cb: (@convention(c) (Int32, Bool) -> Void)?) {
        lock.lock()
        thermalCb = cb
        lock.unlock()
        if cb != nil {
            notifyThermalState()
        }
    }

    private func notifyThermalState() {
        lock.lock()
        let cb = thermalCb
        lock.unlock()
        guard let cb else { return }
        let info = ProcessInfo.processInfo
        cb(Int32(info.thermalState.rawValue), info.isLowPowerModeEnabled)
    }

    func currentThermalState() -> Int32 {
        Int32(ProcessInfo.processInfo.thermalState.rawValue)
    }

    func isLowPowerModeEnabled() -> Bool {
        ProcessInfo.processInfo.isLowPowerModeEnabled
    }

    func hasHardwareKeyboard() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return hardwareKeyboardConnected || sawHardwareKey
    }

    func currentModifierFlags() -> UInt32 {
        lock.lock()
        defer { lock.unlock() }
        return modifierMask
    }

    func popInputEvent() -> String? {
        lock.lock()
        defer { lock.unlock() }
        guard !pendingInputEvents.isEmpty else { return nil }
        return pendingInputEvents.removeFirst()
    }

    func readPasteboardText() -> String? {
        let read: () -> String? = {
            let pb = UIPasteboard.general
            if let s = pb.string, !s.isEmpty {
                return s
            }
            if let u = pb.url {
                return u.absoluteString
            }
            return nil
        }
        return Thread.isMainThread ? read() : DispatchQueue.main.sync(execute: read)
    }

    private func enqueueInputEvent(_ ev: String) {
        lock.lock()
        if pendingInputEvents.count < 512 {
            pendingInputEvents.append(ev)
        }
        lock.unlock()
        notifyInputWake()
    }

    fileprivate func enqueuePaste(shift: Bool) {
        // Read UIPasteboard synchronously inside paste(_:) / Cmd+V so iOS 16+
        // treats the read as a direct user paste action.
        let text = readPasteboardText() ?? ""
        enqueueInputEvent("P:\(shift ? 1 : 0):\(text)")
    }

    fileprivate func enqueueSimpleAction(_ action: String) {
        enqueueInputEvent(action)
    }

    fileprivate func enqueueTextInput(_ text: String) {
        guard !text.isEmpty else { return }
        enqueueInputEvent("T:\(text)")
    }

    fileprivate func enqueueBackspace(count: Int) {
        let clamped = max(1, min(64, count))
        enqueueInputEvent("B:\(clamped)")
    }

    fileprivate func enqueueKeyTap(usage: Int, mods: UInt32) {
        lock.lock()
        if pendingInputEvents.count + 2 <= 512 {
            pendingInputEvents.append("D:\(usage):\(mods):")
            pendingInputEvents.append("U:\(usage):\(mods):")
        }
        lock.unlock()
        notifyInputWake()
    }

    fileprivate func enqueueSelectionRange(widgetId: UInt64, startChar: Int, endChar: Int) {
        let ev = "S:\(widgetId):\(startChar):\(endChar)"
        lock.lock()
        if let last = pendingInputEvents.last, last.hasPrefix("S:\(widgetId):") {
            pendingInputEvents[pendingInputEvents.count - 1] = ev
        } else if pendingInputEvents.count < 512 {
            pendingInputEvents.append(ev)
        }
        lock.unlock()
        notifyInputWake()
    }

    fileprivate func enqueueReplaceRange(widgetId: UInt64, startChar: Int, endChar: Int, text: String) {
        let ev = "R:\(widgetId):\(startChar):\(endChar):\(text)"
        lock.lock()
        if pendingInputEvents.count < 512 {
            pendingInputEvents.append(ev)
        }
        lock.unlock()
        notifyInputWake()
    }

    func syncTextSelection(json: String) {
        guard let data = json.data(using: .utf8),
              let payload = try? JSONDecoder().decode(SyncedTextSnapshotPayload.self, from: data)
        else {
            return
        }
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.configureTextInputTraitsIfNeeded()
            guard let root = self.activeWindow()?.rootViewController?.view else { return }
            let inputView = self.ensureTextInputView(in: root)
            inputView.applySyncedSnapshot(payload)
        }
    }

    func clearTextSelection() {
        DispatchQueue.main.async { [weak self] in
            self?.textInputView?.clearSyncedSnapshot()
        }
    }

    fileprivate func dismissKeyboardFromBar() {
        lock.lock()
        inputBlurred = true
        lock.unlock()
        resignTextInputIfNeeded()
        UIApplication.shared.sendAction(
            #selector(UIResponder.resignFirstResponder),
            to: nil,
            from: nil,
            for: nil
        )
        notifyInputWake()
    }

    fileprivate func withSuppressedBlur(_ body: () -> Void) {
        lock.lock()
        isReloadingTextTraits = true
        lock.unlock()
        body()
        lock.lock()
        isReloadingTextTraits = false
        lock.unlock()
    }

    fileprivate func ensureTextInputView(in root: UIView) -> RustudioIosTextInputView {
        lock.lock()
        let hidden = nativeAccessoryHidden
        let autocorrect = keyboardAutocorrect
        lock.unlock()
        if let existing = textInputView {
            existing.setNativeAccessoryHidden(hidden)
            existing.setAutocorrectEnabled(autocorrect)
            if existing.superview !== root {
                existing.removeFromSuperview()
                existing.frame = root.bounds
                root.addSubview(existing)
            } else if existing.frame != root.bounds {
                existing.frame = root.bounds
            }
            if !BrowserPanel.shared.isVisible && root.subviews.last !== existing {
                root.bringSubviewToFront(existing)
            }
            return existing
        }
        let view = RustudioIosTextInputView(bridge: self)
        view.setNativeAccessoryHidden(hidden)
        view.setAutocorrectEnabled(autocorrect)
        view.frame = root.bounds
        root.addSubview(view)
        textInputView = view
        return view
    }

    @discardableResult
    fileprivate func activateTextInput(in root: UIView) -> Bool {
        guard Thread.isMainThread else { return false }
        guard root.window?.rootViewController?.presentedViewController == nil else { return false }
        let inputView = ensureTextInputView(in: root)
        if inputView.isFirstResponder {
            return true
        }
        return inputView.becomeFirstResponder()
    }

    fileprivate func resignTextInputIfNeeded() {
        guard Thread.isMainThread else { return }
        if let inputView = textInputView, inputView.isFirstResponder {
            inputView.resignFirstResponder()
        }
    }

    private func releaseAllHardwareKeys() {
        lock.lock()
        let held = heldKeyUsages
        heldKeyUsages.removeAll()
        heldModifierUsages.removeAll()
        let hadMods = modifierMask != 0
        modifierMask = 0
        for usage in held {
            if pendingInputEvents.count < 512 {
                pendingInputEvents.append("U:\(usage):0:")
            }
        }
        lock.unlock()
        if !held.isEmpty || hadMods {
            notifyInputWake()
        }
    }

    fileprivate func shouldInterceptWindow(_ window: UIWindow) -> Bool {
        guard window === activeWindow() else { return false }
        guard !BrowserPanel.shared.hasFocus else { return false }
        return window.rootViewController?.presentedViewController == nil
    }

    fileprivate func canPerformEditAction(_ action: Selector) -> Bool {
        if action == #selector(UIResponderStandardEditActions.paste(_:)) {
            return UIPasteboard.general.hasStrings || UIPasteboard.general.hasURLs
        }
        return action == #selector(UIResponderStandardEditActions.copy(_:))
            || action == #selector(UIResponderStandardEditActions.cut(_:))
            || action == #selector(UIResponderStandardEditActions.selectAll(_:))
    }

    private func installAppDelegateOpenURLHookIfNeeded() {
        guard Thread.isMainThread else { return }
        guard !openUrlHookInstalled else { return }
        guard let delegate = UIApplication.shared.delegate else { return }
        if delegate is RustudioAppDelegate {
            openUrlHookInstalled = true
            return
        }
        guard let delegateCls: AnyClass = object_getClass(delegate) else { return }
        openUrlHookInstalled = true

        let openSel = #selector(UIApplicationDelegate.application(_:open:options:))
        let hadMethod = class_getInstanceMethod(delegateCls, openSel) != nil
        let origImp = hadMethod ? class_getMethodImplementation(delegateCls, openSel) : nil
        let openBlock: @convention(block) (AnyObject, UIApplication, NSURL, NSDictionary) -> Bool = { obj, app, nsUrl, options in
            let url = nsUrl as URL
            if RustudioIosBridge.shared.handleIncomingOpenURL(url) {
                return true
            }
            if hadMethod, let origImp {
                let origFn = unsafeBitCast(origImp, to: OrigOpenUrlImp.self)
                return origFn(
                    Unmanaged.passUnretained(obj).toOpaque(),
                    openSel,
                    Unmanaged.passUnretained(app).toOpaque(),
                    Unmanaged.passUnretained(nsUrl).toOpaque(),
                    Unmanaged.passUnretained(options).toOpaque()
                )
            }
            return false
        }
        class_replaceMethod(delegateCls, openSel, imp_implementationWithBlock(openBlock), "B@:@@@")
        if !hadMethod {
            // Force UIKit to refresh its cached delegate `respondsToSelector:` bitmask.
            let app = UIApplication.shared
            app.delegate = nil
            app.delegate = delegate
        }
    }

    func noteLaunchURL(_ url: URL) {
        lock.lock()
        pendingLaunchURL = url
        lock.unlock()
    }

    func clearLaunchURL() {
        lock.lock()
        pendingLaunchURL = nil
        lock.unlock()
    }

    private func flushPendingLaunchURLIfNeeded() {
        lock.lock()
        let url = pendingLaunchURL
        pendingLaunchURL = nil
        lock.unlock()
        if let url {
            _ = handleIncomingOpenURL(url)
        }
    }

    private func enqueuePendingOpenPath(_ path: String) {
        lock.lock()
        if !pendingOpenPaths.contains(path) {
            pendingOpenPaths.append(path)
        }
        lock.unlock()
        notifyInputWake()
    }

    func handleIncomingOpenURL(_ url: URL) -> Bool {
        guard url.isFileURL else { return false }
        let ext = url.pathExtension.lowercased()
        let supported = ["rbxl", "rbxlx", "rbxm", "rbxmx", "lua", "luau"]
        guard supported.contains(ext) else {
            NSLog("[RustudioIosBridge] handleIncomingOpenURL: ignoring unsupported file %@", url.path)
            return false
        }

        let sourceKey = url.resolvingSymlinksInPath().standardizedFileURL.path
        let now = Date()
        lock.lock()
        if lastHandledOpenURLPath == sourceKey,
           let lastAt = lastHandledOpenURLAt,
           now.timeIntervalSince(lastAt) < 2.0
        {
            lock.unlock()
            return true
        }
        lastHandledOpenURLPath = sourceKey
        lastHandledOpenURLAt = now
        lock.unlock()

        // Local Inbox files are already inside our container; import synchronously
        // so `scanInbox()` on `didBecomeActive` cannot race with us.
        if let docs = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask).first {
            let inboxPrefix = docs
                .appendingPathComponent("Inbox", isDirectory: true)
                .resolvingSymlinksInPath()
                .standardizedFileURL
                .path + "/"
            if sourceKey.hasPrefix(inboxPrefix) {
                let importedPath = retainScopedURL(url)
                if sourceKey != importedPath {
                    try? FileManager.default.removeItem(atPath: sourceKey)
                }
                enqueuePendingOpenPath(importedPath)
                return true
            }
        }

        // In-place URLs from Files / iCloud / FileProvider may need to materialize
        // from iCloud or copy a large .rbxl. Start security-scoped access before
        // returning from `application(_:open:options:)`, then run the coordinated
        // copy off the main thread so UIKit launch/resume is never blocked.
        let accessed = url.startAccessingSecurityScopedResource()
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            guard let self else {
                if accessed {
                    url.stopAccessingSecurityScopedResource()
                }
                return
            }
            let importedPath = self.importScopedFile(url, accessed: accessed)
            self.enqueuePendingOpenPath(importedPath)
        }
        return true
    }

    private func installInputHooksIfNeeded() {
        guard Thread.isMainThread else { return }
        installAppDelegateOpenURLHookIfNeeded()
        guard let win = activeWindow() else { return }

        if !editActionHooksInstalled, let root = win.rootViewController?.view {
            editActionHooksInstalled = true
            let viewCls: AnyClass = type(of: root)
            let canPerformSel = #selector(UIResponder.canPerformAction(_:withSender:))
            let origCanPerform = class_getMethodImplementation(viewCls, canPerformSel)
            let canPerformBlock: @convention(block) (AnyObject, Selector, AnyObject?) -> Bool = { obj, action, sender in
                if RustudioIosBridge.shared.canPerformEditAction(action) {
                    return true
                }
                guard let origCanPerform else { return false }
                let origFn = unsafeBitCast(origCanPerform, to: OrigCanPerformImp.self)
                return origFn(
                    Unmanaged.passUnretained(obj).toOpaque(),
                    canPerformSel,
                    action,
                    sender.map { Unmanaged.passUnretained($0).toOpaque() }
                )
            }
            class_replaceMethod(viewCls, canPerformSel, imp_implementationWithBlock(canPerformBlock), "B@::@")

            let pasteBlock: @convention(block) (AnyObject, AnyObject?) -> Void = { _, _ in
                RustudioIosBridge.shared.enqueuePaste(shift: false)
            }
            let copyBlock: @convention(block) (AnyObject, AnyObject?) -> Void = { _, _ in
                RustudioIosBridge.shared.enqueueSimpleAction("A:copy")
            }
            let cutBlock: @convention(block) (AnyObject, AnyObject?) -> Void = { _, _ in
                RustudioIosBridge.shared.enqueueSimpleAction("A:cut")
            }
            let selectAllBlock: @convention(block) (AnyObject, AnyObject?) -> Void = { _, _ in
                RustudioIosBridge.shared.enqueueSimpleAction("A:select_all")
            }
            class_replaceMethod(viewCls, #selector(UIResponderStandardEditActions.paste(_:)), imp_implementationWithBlock(pasteBlock), "v@:@")
            class_replaceMethod(viewCls, #selector(UIResponderStandardEditActions.copy(_:)), imp_implementationWithBlock(copyBlock), "v@:@")
            class_replaceMethod(viewCls, #selector(UIResponderStandardEditActions.cut(_:)), imp_implementationWithBlock(cutBlock), "v@:@")
            class_replaceMethod(viewCls, #selector(UIResponderStandardEditActions.selectAll(_:)), imp_implementationWithBlock(selectAllBlock), "v@:@")
        }

        if !responderHooksInstalled, let root = win.rootViewController?.view {
            responderHooksInstalled = true
            let viewCls: AnyClass = type(of: root)

            let becomeSel = #selector(UIResponder.becomeFirstResponder)
            let origBecome = class_getMethodImplementation(viewCls, becomeSel)
            let becomeBlock: @convention(block) (AnyObject) -> Bool = { obj in
                let bridge = RustudioIosBridge.shared
                if let view = obj as? UIView,
                   !bridge.isRedirectingFirstResponder,
                   view.window?.rootViewController?.presentedViewController == nil
                {
                    bridge.isRedirectingFirstResponder = true
                    defer { bridge.isRedirectingFirstResponder = false }
                    if bridge.activateTextInput(in: view) {
                        return true
                    }
                }
                guard let origBecome else { return false }
                let origFn = unsafeBitCast(origBecome, to: OrigBoolNoArgImp.self)
                return origFn(Unmanaged.passUnretained(obj).toOpaque(), becomeSel)
            }
            class_replaceMethod(viewCls, becomeSel, imp_implementationWithBlock(becomeBlock), "B@:")

            let resignSel = #selector(UIResponder.resignFirstResponder)
            let origResign = class_getMethodImplementation(viewCls, resignSel)
            let resignBlock: @convention(block) (AnyObject) -> Bool = { obj in
                let bridge = RustudioIosBridge.shared
                if !bridge.isRedirectingFirstResponder {
                    bridge.isRedirectingFirstResponder = true
                    bridge.resignTextInputIfNeeded()
                    bridge.isRedirectingFirstResponder = false
                }
                guard let origResign else { return true }
                let origFn = unsafeBitCast(origResign, to: OrigBoolNoArgImp.self)
                return origFn(Unmanaged.passUnretained(obj).toOpaque(), resignSel)
            }
            class_replaceMethod(viewCls, resignSel, imp_implementationWithBlock(resignBlock), "B@:")
        }

        if !windowInputHooksInstalled {
            windowInputHooksInstalled = true
            let winCls: AnyClass = type(of: win)
            installPressHook(cls: winCls, selector: #selector(UIResponder.pressesBegan(_:with:)), phase: 0)
            installPressHook(cls: winCls, selector: #selector(UIResponder.pressesEnded(_:with:)), phase: 1)
            installPressHook(cls: winCls, selector: #selector(UIResponder.pressesCancelled(_:with:)), phase: 2)
        }

        if !pointerHooksInstalled, let root = win.rootViewController?.view {
            pointerHooksInstalled = true
            let hover = UIHoverGestureRecognizer(target: self, action: #selector(handleHoverGesture(_:)))
            // Only accept indirect pointer hover (Magic Keyboard trackpad /
            // Bluetooth mouse), NOT Apple Pencil hover (`UITouch.TouchType.pencil`),
            // which would otherwise emit `PM:` and latch `virtual_mouse_active()`.
            hover.allowedTouchTypes = [UITouch.TouchType.indirectPointer.rawValue as NSNumber]
            root.addGestureRecognizer(hover)

            let scrollPan = UIPanGestureRecognizer(target: self, action: #selector(handleScrollGesture(_:)))
            scrollPan.allowedScrollTypesMask = .all
            scrollPan.minimumNumberOfTouches = 0
            scrollPan.maximumNumberOfTouches = 0
            scrollPan.cancelsTouchesInView = false
            scrollPan.delaysTouchesBegan = false
            scrollPan.delaysTouchesEnded = false
            root.addGestureRecognizer(scrollPan)
        }

        if !pointerLockHooksInstalled, let vc = win.rootViewController {
            pointerLockHooksInstalled = true
            let vcCls: AnyClass = type(of: vc)
            let sel = #selector(getter: UIViewController.prefersPointerLocked)
            let block: @convention(block) (AnyObject) -> Bool = { _ in
                RustudioIosBridge.shared.isPointerLockedWanted()
            }
            class_replaceMethod(vcCls, sel, imp_implementationWithBlock(block), "B@:")
        }
    }

    private func isPointerLockedWanted() -> Bool {
        lock.lock()
        let v = pointerLockedWanted
        lock.unlock()
        return v
    }

    func setPointerCapture(_ capture: Bool) {
        lock.lock()
        let changed = pointerLockedWanted != capture
        pointerLockedWanted = capture
        lock.unlock()
        guard changed else { return }
        DispatchQueue.main.async { [weak self] in
            self?.activeWindow()?.rootViewController?.setNeedsUpdateOfPrefersPointerLocked()
        }
    }

    @objc private func handleHoverGesture(_ recognizer: UIHoverGestureRecognizer) {
        guard let view = recognizer.view else { return }
        switch recognizer.state {
        case .began, .changed:
            let pt = recognizer.location(in: view)
            guard pt.x.isFinite && pt.y.isFinite else { return }
            lock.lock()
            lastMousePos = pt
            let ev = "PM:\(pt.x):\(pt.y)"
            if let last = pendingInputEvents.last, last.hasPrefix("PM:") {
                pendingInputEvents[pendingInputEvents.count - 1] = ev
            } else if pendingInputEvents.count < 512 {
                pendingInputEvents.append(ev)
            }
            lock.unlock()
            notifyInputWake()
        case .ended, .cancelled:
            enqueueSimpleAction("PG")
        default:
            break
        }
    }

    @objc private func handleScrollGesture(_ recognizer: UIPanGestureRecognizer) {
        guard let view = recognizer.view else { return }
        switch recognizer.state {
        case .began:
            lastScrollTranslation = .zero
            let tr = recognizer.translation(in: view)
            let dx = tr.x
            let dy = tr.y
            lastScrollTranslation = tr
            if abs(dx) > 0.001 || abs(dy) > 0.001 {
                enqueueMouseWheel(dx: Float(dx), dy: Float(dy))
            }
        case .changed:
            let tr = recognizer.translation(in: view)
            let dx = tr.x - lastScrollTranslation.x
            let dy = tr.y - lastScrollTranslation.y
            lastScrollTranslation = tr
            if abs(dx) > 0.001 || abs(dy) > 0.001 {
                enqueueMouseWheel(dx: Float(dx), dy: Float(dy))
            }
        case .ended, .cancelled, .failed:
            lastScrollTranslation = .zero
        default:
            break
        }
    }

    private func enqueueMouseWheel(dx: Float, dy: Float) {
        guard dx.isFinite && dy.isFinite else { return }
        lock.lock()
        if let last = pendingInputEvents.last, last.hasPrefix("PW:") {
            let parts = last.dropFirst(3).split(separator: ":")
            if parts.count == 2, let oldX = Float(parts[0]), let oldY = Float(parts[1]) {
                pendingInputEvents[pendingInputEvents.count - 1] = "PW:\(oldX + dx):\(oldY + dy)"
                lock.unlock()
                notifyInputWake()
                return
            }
        }
        if pendingInputEvents.count < 512 {
            pendingInputEvents.append("PW:\(dx):\(dy)")
        }
        lock.unlock()
        notifyInputWake()
    }

    private func enqueueMouseDelta(dx: Float, dy: Float) {
        guard dx.isFinite && dy.isFinite else { return }
        lock.lock()
        if let last = pendingInputEvents.last, last.hasPrefix("MD:") {
            let parts = last.dropFirst(3).split(separator: ":")
            if parts.count == 2, let oldX = Float(parts[0]), let oldY = Float(parts[1]) {
                pendingInputEvents[pendingInputEvents.count - 1] = "MD:\(oldX + dx):\(oldY + dy)"
                lock.unlock()
                notifyInputWake()
                return
            }
        }
        if pendingInputEvents.count < 512 {
            pendingInputEvents.append("MD:\(dx):\(dy)")
        }
        lock.unlock()
        notifyInputWake()
    }

    private func enqueueMouseButton(button: Int, pressed: Bool) {
        lock.lock()
        let pt = lastMousePos
        if pendingInputEvents.count < 512 {
            pendingInputEvents.append("MB:\(button):\(pressed ? 1 : 0):\(pt.x):\(pt.y)")
        }
        lock.unlock()
        notifyInputWake()
    }

    private func attachHardwareMouse(_ mouse: GCMouse) {
        guard attachedMouse !== mouse else { return }
        attachedMouse = mouse
        guard let input = mouse.mouseInput else { return }

        input.middleButton?.pressedChangedHandler = { [weak self] _, _, pressed in
            self?.enqueueMouseButton(button: 3, pressed: pressed)
        }
        input.leftButton.pressedChangedHandler = { [weak self] _, _, pressed in
            guard let self, self.isPointerLockedWanted() else { return }
            self.enqueueMouseButton(button: 1, pressed: pressed)
        }
        input.rightButton?.pressedChangedHandler = { [weak self] _, _, pressed in
            guard let self, self.isPointerLockedWanted() else { return }
            self.enqueueMouseButton(button: 2, pressed: pressed)
        }
        input.mouseMovedHandler = { [weak self] _, deltaX, deltaY in
            guard let self, self.isPointerLockedWanted() else { return }
            // GCMouse deltaY is +Y up; egui screen space is +Y down.
            self.enqueueMouseDelta(dx: deltaX, dy: -deltaY)
        }
        input.scroll.valueChangedHandler = { [weak self] _, xValue, yValue in
            guard let self, self.isPointerLockedWanted() else { return }
            if abs(xValue) > 0.001 || abs(yValue) > 0.001 {
                self.enqueueMouseWheel(dx: xValue * 24.0, dy: yValue * 24.0)
            }
        }
    }

    private func installPressHook(cls: AnyClass, selector: Selector, phase: UInt8) {
        let origImp = class_getMethodImplementation(cls, selector)
        let block: @convention(block) (AnyObject, NSSet, UIPressesEvent?) -> Void = { obj, presses, event in
            let forward: (NSSet) -> Void = { set in
                guard let origImp else { return }
                let origFn = unsafeBitCast(origImp, to: OrigPressesImp.self)
                origFn(
                    Unmanaged.passUnretained(obj).toOpaque(),
                    selector,
                    Unmanaged.passUnretained(set).toOpaque(),
                    event.map { Unmanaged.passUnretained($0).toOpaque() }
                )
            }
            guard let window = obj as? UIWindow, RustudioIosBridge.shared.shouldInterceptWindow(window) else {
                forward(presses)
                return
            }
            let unhandled = RustudioIosBridge.shared.handlePresses(window: window, presses: presses, phase: phase)
            if !unhandled.isEmpty {
                forward(unhandled as NSSet)
            }
        }
        class_replaceMethod(cls, selector, imp_implementationWithBlock(block), "v@:@@")
    }

    private static func maskFromFlags(_ flags: UIKeyModifierFlags) -> UInt32 {
        var m: UInt32 = 0
        if flags.contains(.shift) { m |= 1 }
        if flags.contains(.control) { m |= 2 }
        if flags.contains(.alternate) { m |= 4 }
        if flags.contains(.command) { m |= 8 }
        return m
    }

    private static func maskFromModifierUsages(_ usages: Set<Int>) -> UInt32 {
        var m: UInt32 = 0
        if usages.contains(0xE1) || usages.contains(0xE5) { m |= 1 }
        if usages.contains(0xE0) || usages.contains(0xE4) { m |= 2 }
        if usages.contains(0xE2) || usages.contains(0xE6) { m |= 4 }
        if usages.contains(0xE3) || usages.contains(0xE7) { m |= 8 }
        return m
    }

    private static func isMappedHidUsage(_ u: Int) -> Bool {
        (0x04...0x1D).contains(u)
            || (0x1E...0x31).contains(u)
            || (0x33...0x38).contains(u)
            || (0x3A...0x45).contains(u)
            || (0x49...0x52).contains(u)
            || u == 0x54
            || (0x56...0x63).contains(u)
    }

    private static func isTextControlKey(_ u: Int) -> Bool {
        u == 0x29 || u == 0x2B || (0x3A...0x45).contains(u) || (0x49...0x52).contains(u)
    }

    private static func logicalTag(_ key: UIKey) -> String {
        let s = key.charactersIgnoringModifiers
        if s.count == 1, let sc = s.unicodeScalars.first, sc.isASCII, sc.value >= 0x21, sc.value <= 0x7E {
            return s
        }
        return ""
    }

    fileprivate func handlePresses(window: UIWindow, presses: NSSet, phase: UInt8) -> Set<UIPress> {
        var unhandled = Set<UIPress>()
        let textFocused =
            (window.rootViewController?.view?.isFirstResponder == true)
            || (textInputView?.isFirstResponder == true)
        let hasMarkedText = textInputView?.hasActiveMarkedText == true
        var wakeNeeded = false

        for case let press as UIPress in presses {
            guard let key = press.key else {
                unhandled.insert(press)
                continue
            }
            let usage = Int(key.keyCode.rawValue)

            // Pure modifier keys (Left/Right Ctrl, Shift, Alt, Command):
            // Track live modifierMask and still forward to super so UIKeyInput
            // knows Shift/Option state while typing into focused text fields.
            if (0xE0...0xE7).contains(usage) {
                lock.lock()
                if phase == 0 {
                    sawHardwareKey = true
                    heldModifierUsages.insert(usage)
                } else {
                    heldModifierUsages.remove(usage)
                }
                modifierMask = Self.maskFromModifierUsages(heldModifierUsages)
                lock.unlock()
                wakeNeeded = true
                unhandled.insert(press)
                continue
            }

            // KeyUp / Cancelled: always match any key we consumed on KeyDown,
            // even if focus changed in between, so keys never stick.
            if phase != 0 {
                let mods = Self.maskFromFlags(key.modifierFlags)
                lock.lock()
                let wasHeld = heldKeyUsages.remove(usage) != nil
                modifierMask = mods
                if wasHeld && pendingInputEvents.count < 512 {
                    pendingInputEvents.append("U:\(usage):\(mods):\(Self.logicalTag(key))")
                }
                lock.unlock()
                if wasHeld {
                    wakeNeeded = true
                } else {
                    unhandled.insert(press)
                }
                continue
            }

            // KeyDown (phase == 0)
            let mods = Self.maskFromFlags(key.modifierFlags)
            lock.lock()
            sawHardwareKey = true
            modifierMask = mods
            lock.unlock()

            // Cmd/Ctrl+V / Cmd/Ctrl+Shift+V / Cmd/Ctrl+C / Cmd/Ctrl+X (regardless of text focus)
            if (mods & (2 | 8)) != 0 && (mods & 4) == 0 {
                let ch = key.charactersIgnoringModifiers.lowercased()
                if ch == "v" || usage == 0x19 {
                    enqueuePaste(shift: (mods & 1) != 0)
                    continue
                }
                if (ch == "c" || usage == 0x06) && (mods & 1) == 0 {
                    enqueueSimpleAction("A:copy")
                    continue
                }
                if (ch == "x" || usage == 0x1B) && (mods & 1) == 0 {
                    enqueueSimpleAction("A:cut")
                    continue
                }
            }

            guard Self.isMappedHidUsage(usage) else {
                unhandled.insert(press)
                continue
            }

            if textFocused {
                // Let `RustudioIosTextInputView` (`UITextInput`) handle plain/Shift/Option
                // typing and plain/Shift Backspace (preserves dead keys, accents, CJK
                // composition, and OS key-repeat with zero double-input).
                // Intercept plain Return directly unless an IME composition is active, so
                // iPadOS hardware keyboard Return can never be dropped by focus navigation.
                let interceptInText =
                    (mods & (2 | 8)) != 0
                    || Self.isTextControlKey(usage)
                    || ((usage == 0x28 || usage == 0x58) && (mods != 0 || !hasMarkedText))
                    || (usage == 0x2A && (mods & (2 | 4 | 8)) != 0)
                if !interceptInText {
                    unhandled.insert(press)
                    continue
                }
            }

            lock.lock()
            heldKeyUsages.insert(usage)
            if pendingInputEvents.count < 512 {
                pendingInputEvents.append("D:\(usage):\(mods):\(Self.logicalTag(key))")
            }
            lock.unlock()
            wakeNeeded = true
        }

        if wakeNeeded {
            notifyInputWake()
        }
        return unhandled
    }

    private func scanInbox() {
        guard let docs = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask).first else {
            return
        }
        let inbox = docs.appendingPathComponent("Inbox", isDirectory: true)
        guard let items = try? FileManager.default.contentsOfDirectory(
            at: inbox,
            includingPropertiesForKeys: nil,
            options: [.skipsHiddenFiles]
        ) else { return }

        let importedDir = docs.appendingPathComponent("Imported", isDirectory: true)
        try? FileManager.default.createDirectory(at: importedDir, withIntermediateDirectories: true)

        for src in items {
            let ext = src.pathExtension.lowercased()
            guard ["rbxl", "rbxlx", "rbxm", "rbxmx"].contains(ext) else { continue }
            var dest = importedDir.appendingPathComponent(src.lastPathComponent)
            if FileManager.default.fileExists(atPath: dest.path) {
                let stem = src.deletingPathExtension().lastPathComponent
                let stamp = Int(Date().timeIntervalSince1970)
                dest = importedDir.appendingPathComponent("\(stem)-\(stamp).\(ext)")
            }
            if (try? FileManager.default.moveItem(at: src, to: dest)) != nil {
                lock.lock()
                pendingOpenPaths.append(dest.path)
                lock.unlock()
            }
        }
    }

    func onSceneDidBecomeActive() {
        configureTextInputTraitsIfNeeded()
        installInputHooksIfNeeded()
        flushPendingLaunchURLIfNeeded()
        scanInbox()
        notifyThermalState()
    }

    func attachWindowScene(_ windowScene: UIWindowScene, delegate: RustudioSceneDelegate) {
        // If winit already created a window before `willConnectTo`, bind it to
        // the newly connected scene so it renders instead of staying invisible.
        guard delegate.window == nil else { return }
        let isWinitWindow: (UIWindow) -> Bool = {
            NSStringFromClass(type(of: $0)) == "WinitUIWindow"
        }
        var existing = windowScene.windows.first(where: isWinitWindow)
        if existing == nil {
            // An orphan `WinitUIWindow` created via `initWithFrame:` before
            // `connectedScenes` had the scene has `windowScene == nil` and is
            // absent from `windowScene.windows`. Query `UIApplication.windows`
            // dynamically to avoid SDK deprecation diagnostics.
            let sel = Selector(("windows"))
            if UIApplication.shared.responds(to: sel),
               let appWindows = UIApplication.shared.perform(sel)?.takeUnretainedValue() as? [UIWindow]
            {
                existing = appWindows.first(where: { isWinitWindow($0) && $0.windowScene == nil })
                    ?? appWindows.first(where: isWinitWindow)
            }
        }
        if let existing {
            if existing.windowScene !== windowScene {
                existing.windowScene = windowScene
            }
            delegate.window = existing
            existing.makeKeyAndVisible()
        }
    }

    func activeWindow() -> UIWindow? {
        for scene in UIApplication.shared.connectedScenes {
            guard let windowScene = scene as? UIWindowScene else { continue }
            if let key = windowScene.windows.first(where: { $0.isKeyWindow }) {
                return key
            }
            if let first = windowScene.windows.first {
                return first
            }
        }
        return nil
    }

    func topViewController() -> UIViewController? {
        guard var vc = activeWindow()?.rootViewController else { return nil }
        while let presented = vc.presentedViewController {
            vc = presented
        }
        return vc
    }

    func safeInsets() -> (Float, Float, Float, Float) {
        if Thread.isMainThread {
            configureTextInputTraitsIfNeeded()
            if let win = activeWindow() {
                let insets = win.safeAreaInsets
                var l = Float(insets.left)
                let t = Float(insets.top)
                var r = Float(insets.right)
                let b = Float(insets.bottom)
                // iOS reports symmetrical horizontal safe-area insets in landscape
                // (e.g. 47-59pt on both left and right) even though the notch /
                // Dynamic Island is only on one edge. Keep full clearance on the
                // hardware-cutout edge and trim the opposite edge to 8pt so HUD
                // bars and docked drawers sit cleanly near the screen edge.
                // (`play_safe_insets_dp` still takes `l.max(r)` for symmetrical
                // Roblox Play mode.)
                if l > 24.0 && r > 24.0 && abs(l - r) < 4.0 {
                    switch win.windowScene?.interfaceOrientation {
                    case .landscapeRight:
                        // Top of phone (notch/Dynamic Island) is on the left edge.
                        r = min(r, 8.0)
                    case .landscapeLeft:
                        // Top of phone (notch/Dynamic Island) is on the right edge.
                        l = min(l, 8.0)
                    default:
                        break
                    }
                }
                let cur = (l, t, r, b)
                lock.lock()
                cachedSafeInsets = cur
                lock.unlock()
                return cur
            }
        }
        lock.lock()
        defer { lock.unlock() }
        return cachedSafeInsets
    }

    func imeHeight() -> Float {
        lock.lock()
        defer { lock.unlock() }
        return imeHeightDp
    }

    func takeInputBlurred() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        let v = inputBlurred
        inputBlurred = false
        return v
    }

    func lowMemory() -> Bool {
        let avail = os_proc_available_memory()
        if avail > 0 && avail < 160 * 1024 * 1024 {
            return true
        }
        lock.lock()
        defer { lock.unlock() }
        // Keep passive low-memory queries non-consuming for a short window so
        // VRAM caps / streaming / CoreScripts never steal a one-shot warning
        // before the main trim handler runs.
        if let ts = lastMemoryWarning {
            if Date().timeIntervalSince(ts) < 5.0 {
                return true
            }
            lastMemoryWarning = nil
        }
        return false
    }

    func takeMemoryWarning() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        // Consume each UIApplicationDidReceiveMemoryWarningNotification once
        // in the main trim handler instead of keeping it latched forever.
        if pendingMemoryWarningTrim {
            pendingMemoryWarningTrim = false
            return true
        }
        return false
    }

    func takePendingOpenPath() -> String? {
        lock.lock()
        defer { lock.unlock() }
        guard !pendingOpenPaths.isEmpty else { return nil }
        return pendingOpenPaths.removeFirst()
    }

    func retainScopedURL(_ url: URL) -> String {
        let accessed = url.startAccessingSecurityScopedResource()
        return importScopedFile(url, accessed: accessed)
    }

    private func importScopedFile(_ url: URL, accessed: Bool) -> String {
        let resolvedURL = url.resolvingSymlinksInPath().standardizedFileURL
        let resolvedPath = resolvedURL.path
        let fm = FileManager.default

        let retainAndReturnOriginal: () -> String = {
            if accessed {
                self.lock.lock()
                self.activeScopedURLs.append(url)
                self.lock.unlock()
            }
            return resolvedPath
        }
        let releaseAccess: () -> Void = {
            if accessed {
                url.stopAccessingSecurityScopedResource()
            }
        }

        // Directories (folder picker / Save-to-Folder) stay live via security-scoped URL.
        var isDir: ObjCBool = false
        let exists = fm.fileExists(atPath: resolvedPath, isDirectory: &isDir)
        let resourceIsDir = (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory)
            ?? (try? resolvedURL.resourceValues(forKeys: [.isDirectoryKey]).isDirectory)
            ?? false
        if (exists && isDir.boolValue) || resourceIsDir || resolvedURL.hasDirectoryPath {
            return retainAndReturnOriginal()
        }

        // Unconditionally copy every picked/opened non-directory file into
        // `Documents/Imported/pick_<ms>/<filename>` via NSFileCoordinator so
        // iCloud/FileProvider downloads complete and UIKit sandbox/tmp purges
        // never invalidate the path before Rust opens it asynchronously.
        guard let docs = fm.urls(for: .documentDirectory, in: .userDomainMask).first else {
            NSLog("[RustudioIosBridge] importScopedFile: missing Documents directory for %@", resolvedPath)
            return retainAndReturnOriginal()
        }
        let imported = docs.appendingPathComponent("Imported", isDirectory: true)
        let stamp = Int64(Date().timeIntervalSince1970 * 1000.0)
        let rawName = resolvedURL.lastPathComponent.isEmpty ? url.lastPathComponent : resolvedURL.lastPathComponent
        let fileName = rawName.isEmpty ? "imported_file" : rawName
        var slotDir = imported.appendingPathComponent("pick_\(stamp)", isDirectory: true)
        if fm.fileExists(atPath: slotDir.appendingPathComponent(fileName).path) {
            lock.lock()
            pickSequence &+= 1
            let seq = pickSequence
            lock.unlock()
            slotDir = imported.appendingPathComponent("pick_\(stamp)_\(seq)", isDirectory: true)
        }
        do {
            try fm.createDirectory(at: slotDir, withIntermediateDirectories: true)
        } catch {
            NSLog("[RustudioIosBridge] importScopedFile: createDirectory failed for %@: %@", slotDir.path, error.localizedDescription)
            return retainAndReturnOriginal()
        }

        let dest = slotDir.appendingPathComponent(fileName)
        var coordinatorError: NSError?
        var copyError: Error?
        var copiedPath: String?

        let coordinator = NSFileCoordinator(filePresenter: nil)
        coordinator.coordinate(readingItemAt: url, options: [], error: &coordinatorError) { coordinatedURL in
            let srcURL = coordinatedURL.resolvingSymlinksInPath().standardizedFileURL
            do {
                if fm.fileExists(atPath: dest.path) {
                    try fm.removeItem(at: dest)
                }
                try fm.copyItem(at: srcURL, to: dest)
                copiedPath = dest.path
            } catch let firstErr {
                do {
                    let data = try Data(contentsOf: srcURL)
                    try data.write(to: dest, options: .atomic)
                    copiedPath = dest.path
                } catch let secondErr {
                    copyError = secondErr
                    NSLog(
                        "[RustudioIosBridge] importScopedFile: coordinated copy failed for %@ (copyItem: %@, Data: %@)",
                        srcURL.path,
                        firstErr.localizedDescription,
                        secondErr.localizedDescription
                    )
                }
            }
        }

        if let coordinatorError {
            NSLog(
                "[RustudioIosBridge] importScopedFile: NSFileCoordinator error for %@: %@",
                url.path,
                coordinatorError.localizedDescription
            )
        }
        if let copiedPath {
            releaseAccess()
            return copiedPath
        }

        if coordinatorError != nil || copyError != nil {
            do {
                if fm.fileExists(atPath: dest.path) {
                    try fm.removeItem(at: dest)
                }
                try fm.copyItem(at: resolvedURL, to: dest)
                releaseAccess()
                return dest.path
            } catch let directCopyErr {
                do {
                    let data = try Data(contentsOf: resolvedURL)
                    try data.write(to: dest, options: .atomic)
                    releaseAccess()
                    return dest.path
                } catch let directDataErr {
                    NSLog(
                        "[RustudioIosBridge] importScopedFile: direct fallback copy failed for %@ (copyItem: %@, Data: %@)",
                        resolvedPath,
                        directCopyErr.localizedDescription,
                        directDataErr.localizedDescription
                    )
                }
            }
        }
        return retainAndReturnOriginal()
    }

    func showKeyboard() {
        lock.lock()
        inputBlurred = false
        lock.unlock()
        DispatchQueue.main.async {
            self.configureTextInputTraitsIfNeeded()
            if let root = self.activeWindow()?.rootViewController?.view {
                let inputView = self.ensureTextInputView(in: root)
                inputView.setUseEmptyInputView(false)
                self.activateTextInput(in: root)
            }
        }
    }

    func hideKeyboard() {
        DispatchQueue.main.async {
            guard !BrowserPanel.shared.hasFocus else { return }
            self.textInputView?.setUseEmptyInputView(false)
            self.resignTextInputIfNeeded()
            UIApplication.shared.sendAction(
                #selector(UIResponder.resignFirstResponder),
                to: nil,
                from: nil,
                for: nil
            )
        }
    }

    func setKeyboardAccessoryHidden(_ hidden: Bool) {
        lock.lock()
        let changed = nativeAccessoryHidden != hidden
        nativeAccessoryHidden = hidden
        lock.unlock()
        guard changed else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.lock.lock()
            let current = self.nativeAccessoryHidden
            self.lock.unlock()
            self.textInputView?.setNativeAccessoryHidden(current)
        }
    }

    func setKeyboardAutocorrect(_ enabled: Bool) {
        lock.lock()
        let changed = keyboardAutocorrect != enabled
        keyboardAutocorrect = enabled
        lock.unlock()
        guard changed else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.lock.lock()
            let current = self.keyboardAutocorrect
            self.lock.unlock()
            self.textInputView?.setAutocorrectEnabled(current)
        }
    }

    func setOrientation(mode: UInt8) {
        DispatchQueue.main.async {
            guard #available(iOS 16.0, *) else { return }
            guard let scene = self.activeWindow()?.windowScene else { return }
            let mask: UIInterfaceOrientationMask
            switch mode {
            case 1: mask = .landscape
            case 2: mask = .portrait
            case 3:
                switch scene.interfaceOrientation {
                case .portrait: mask = .portrait
                case .portraitUpsideDown: mask = .portraitUpsideDown
                case .landscapeLeft: mask = .landscapeLeft
                case .landscapeRight: mask = .landscapeRight
                default: mask = .allButUpsideDown
                }
            default: mask = .allButUpsideDown
            }
            scene.requestGeometryUpdate(.iOS(interfaceOrientations: mask)) { _ in }
        }
    }

    func haptic(kind: UInt8) {
        DispatchQueue.main.async {
            switch kind {
            case 0:
                let g = UISelectionFeedbackGenerator()
                g.prepare()
                g.selectionChanged()
            case 1:
                let g = UIImpactFeedbackGenerator(style: .light)
                g.prepare()
                g.impactOccurred()
            case 2:
                let g = UIImpactFeedbackGenerator(style: .heavy)
                g.prepare()
                g.impactOccurred()
            default:
                let g = UINotificationFeedbackGenerator()
                g.prepare()
                g.notificationOccurred(.success)
            }
        }
    }

    func shareText(title: String, text: String) -> Bool {
        DispatchQueue.main.async {
            guard let presenter = self.topViewController() else { return }
            let vc = UIActivityViewController(activityItems: [text], applicationActivities: nil)
            if !title.isEmpty {
                vc.setValue(title, forKey: "subject")
            }
            if let pop = vc.popoverPresentationController {
                pop.sourceView = presenter.view
                pop.sourceRect = CGRect(
                    x: presenter.view.bounds.midX,
                    y: presenter.view.bounds.midY,
                    width: 1,
                    height: 1
                )
            }
            presenter.present(vc, animated: true)
        }
        return true
    }

    func openURL(_ urlStr: String) {
        guard let url = URL(string: urlStr) else { return }
        DispatchQueue.main.async {
            UIApplication.shared.open(url, options: [:], completionHandler: nil)
        }
    }

    func presentAlert(title: String, body: String) {
        DispatchQueue.main.async {
            guard let presenter = self.topViewController() else { return }
            let alert = UIAlertController(title: title, message: body, preferredStyle: .alert)
            alert.addAction(UIAlertAction(title: "OK", style: .default))
            presenter.present(alert, animated: true)
        }
    }

    /// Blocking worker-thread entry point for file/folder pickers and Save dialogs.
    func runFileDialog(mode: UInt8, title: String, defaultName: String, extensionsCsv: String) -> String? {
        if Thread.isMainThread {
            return nil
        }
        let sem = DispatchSemaphore(value: 0)
        var resultPaths: [String] = []

        DispatchQueue.main.async {
            guard let presenter = self.topViewController() else {
                sem.signal()
                return
            }

            if mode == 3 {
                self.presentSaveDialog(
                    on: presenter,
                    title: title.isEmpty ? "Save File" : title,
                    defaultName: defaultName.isEmpty ? "place.rbxl" : defaultName
                ) { chosen in
                    if let chosen { resultPaths = [chosen] }
                    sem.signal()
                }
                return
            }

            let allowMulti = (mode == 1)
            let isFolder = (mode == 2)
            let types: [UTType] = isFolder ? [.folder] : self.contentTypes(from: extensionsCsv)
            let picker = UIDocumentPickerViewController(forOpeningContentTypes: types, asCopy: !isFolder)
            picker.allowsMultipleSelection = allowMulti
            picker.shouldShowFileExtensions = true

            let coord = DocumentPickerCoordinator { [weak self] urls in
                guard let self else {
                    sem.signal()
                    return
                }
                resultPaths = urls.map { self.retainScopedURL($0) }
                self.activePickerDelegate = nil
                sem.signal()
            }
            self.activePickerDelegate = coord
            picker.delegate = coord
            picker.presentationController?.delegate = coord
            presenter.present(picker, animated: true)
        }

        sem.wait()
        return resultPaths.isEmpty ? nil : resultPaths.joined(separator: "\n")
    }

    private func presentSaveDialog(
        on presenter: UIViewController,
        title: String,
        defaultName: String,
        completion: @escaping (String?) -> Void
    ) {
        let alert = UIAlertController(
            title: title,
            message: "Save to On My iPhone/iPad > Rustudio, or choose any folder in the Files app.",
            preferredStyle: .alert
        )
        alert.addTextField { tf in
            tf.text = defaultName
            tf.placeholder = "filename"
            tf.clearButtonMode = .whileEditing
        }

        alert.addAction(UIAlertAction(title: "Save to Files…", style: .default) { [weak self, weak alert] _ in
            guard let self else {
                completion(nil)
                return
            }
            let raw = alert?.textFields?.first?.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            var safeName = (raw.isEmpty ? defaultName : raw).replacingOccurrences(of: "/", with: "_")
            if safeName.hasPrefix(".") {
                safeName = "file" + safeName
            }
            let stamp = Int64(Date().timeIntervalSince1970 * 1000.0)
            self.lock.lock()
            self.pickSequence &+= 1
            let seq = self.pickSequence
            self.lock.unlock()
            let fm = FileManager.default
            let stageDir = fm.temporaryDirectory.appendingPathComponent(
                "rustudio_export_\(stamp)_\(seq)",
                isDirectory: true
            )
            do {
                try fm.createDirectory(at: stageDir, withIntermediateDirectories: true)
            } catch {
                NSLog("[RustudioIosBridge] presentSaveDialog: createDirectory failed for %@: %@", stageDir.path, error.localizedDescription)
                completion(nil)
                return
            }
            let stagedPath = stageDir.appendingPathComponent(safeName).path
            self.watchAndPresentExportPicker(stageDir: stageDir, expectedName: safeName)
            completion(stagedPath)
        })

        alert.addAction(UIAlertAction(title: "Save to Rustudio Folder", style: .default) { [weak alert] _ in
            let raw = alert?.textFields?.first?.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let safeName = (raw.isEmpty ? defaultName : raw).replacingOccurrences(of: "/", with: "_")
            guard let docs = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask).first else {
                completion(nil)
                return
            }
            try? FileManager.default.createDirectory(at: docs, withIntermediateDirectories: true)
            completion(docs.appendingPathComponent(safeName).path)
        })

        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel) { _ in
            completion(nil)
        })

        presenter.present(alert, animated: true)
    }

    private func watchAndPresentExportPicker(stageDir: URL, expectedName: String) {
        let expectedStem = (expectedName as NSString).deletingPathExtension
        DispatchQueue.global(qos: .userInitiated).async {
            let fm = FileManager.default
            let deadline = Date().addingTimeInterval(300.0)
            var prevSignature: String?
            var stablePolls = 0

            while Date() < deadline {
                Thread.sleep(forTimeInterval: 0.12)
                guard let items = try? fm.contentsOfDirectory(
                    at: stageDir,
                    includingPropertiesForKeys: [.isRegularFileKey, .fileSizeKey, .contentModificationDateKey],
                    options: []
                ), !items.isEmpty else {
                    prevSignature = nil
                    stablePolls = 0
                    continue
                }

                var hasTmp = false
                var ready: [(url: URL, name: String, size: Int, mtime: TimeInterval)] = []
                var totalBytes = 0

                for item in items {
                    let name = item.lastPathComponent
                    if name.hasSuffix(".tmp") || name.hasPrefix(".rustudio_") {
                        hasTmp = true
                        continue
                    }
                    if name.hasPrefix(".") {
                        continue
                    }
                    let vals = try? item.resourceValues(
                        forKeys: [.isRegularFileKey, .fileSizeKey, .contentModificationDateKey]
                    )
                    guard vals?.isRegularFile == true else { continue }
                    let size = vals?.fileSize ?? 0
                    let mtime = vals?.contentModificationDate?.timeIntervalSince1970 ?? 0
                    totalBytes += size
                    ready.append((url: item, name: name, size: size, mtime: mtime))
                }

                if hasTmp || ready.isEmpty || totalBytes <= 0 {
                    prevSignature = nil
                    stablePolls = 0
                    continue
                }

                ready.sort { a, b in
                    let aPrimary = (a.name == expectedName)
                        || (!expectedStem.isEmpty && a.name.hasPrefix(expectedStem))
                    let bPrimary = (b.name == expectedName)
                        || (!expectedStem.isEmpty && b.name.hasPrefix(expectedStem))
                    if aPrimary != bPrimary { return aPrimary }
                    return a.name < b.name
                }

                let sig = ready.map { "\($0.name):\($0.size):\($0.mtime)" }.joined(separator: "|")
                if sig == prevSignature {
                    stablePolls += 1
                    if stablePolls >= 2 {
                        let urls = ready.map { $0.url }
                        DispatchQueue.main.async {
                            self.presentExportPicker(urls: urls, stageDir: stageDir, attempt: 0)
                        }
                        return
                    }
                } else {
                    prevSignature = sig
                    stablePolls = 0
                }
            }

            self.finishExport(stageDir: stageDir, outcome: .nothingStaged)
        }
    }

    private func presentExportPicker(urls: [URL], stageDir: URL, attempt: Int) {
        guard Thread.isMainThread else {
            DispatchQueue.main.async { [weak self] in
                self?.presentExportPicker(urls: urls, stageDir: stageDir, attempt: attempt)
            }
            return
        }
        guard let presenter = self.topViewController(),
              !presenter.isBeingDismissed,
              !presenter.isBeingPresented,
              !(presenter is UIAlertController)
        else {
            if attempt < 25 {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.12) { [weak self] in
                    self?.presentExportPicker(urls: urls, stageDir: stageDir, attempt: attempt + 1)
                }
            } else {
                finishExport(stageDir: stageDir, outcome: .failed, detail: "the Files picker could not be opened")
            }
            return
        }

        let picker = UIDocumentPickerViewController(forExporting: urls, asCopy: true)
        picker.shouldShowFileExtensions = true
        // UIKit hands back the copies' URLs once they are made, none on Cancel.
        let coord = DocumentPickerCoordinator { copies in
            self.activeExportPickerDelegate = nil
            self.finishExport(stageDir: stageDir, outcome: copies.isEmpty ? .cancelled : .written)
        }
        self.activeExportPickerDelegate = coord
        picker.delegate = coord
        picker.presentationController?.delegate = coord
        presenter.present(picker, animated: true)
    }

    private func contentTypes(from csv: String) -> [UTType] {
        let exts = csv
            .split(separator: ",")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() }
            .filter { !$0.isEmpty && $0 != "*" }
        if exts.isEmpty {
            return [.item]
        }
        var out: [UTType] = []
        for ext in exts {
            if let ut = UTType(filenameExtension: ext), !out.contains(ut) {
                out.append(ut)
            }
        }
        // Always include generic data/item UTIs: even declared Info.plist extensions
        // (.rbxl/.rbxlx/.rbxm/.rbxmx/.luau) downloaded via Safari/Discord/iCloud
        // frequently arrive tagged as public.data and would otherwise be greyed out.
        if !out.contains(.data) {
            out.append(.data)
        }
        if !out.contains(.item) {
            out.append(.item)
        }
        return out
    }
}

/// How a staged export ended: `ExportOutcome::from_native` (export_outcome.rs).
private enum ExportOutcome: Int32 {
    case written = 0
    case cancelled = 1
    case failed = 2
    case nothingStaged = 3
}

private final class DocumentPickerCoordinator: NSObject, UIDocumentPickerDelegate, UIAdaptivePresentationControllerDelegate {
    private let completion: ([URL]) -> Void
    private var completed = false

    init(completion: @escaping ([URL]) -> Void) {
        self.completion = completion
    }

    private func finish(_ urls: [URL]) {
        guard !completed else { return }
        completed = true
        completion(urls)
    }

    func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
        finish(urls)
    }

    func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
        finish([])
    }

    func presentationControllerDidDismiss(_ presentationController: UIPresentationController) {
        finish([])
    }
}

private func dupCString(_ s: String?) -> UnsafeMutablePointer<CChar>? {
    guard let s, !s.isEmpty else { return nil }
    return strdup(s)
}

@_cdecl("rustudio_ios_init_bridge")
public func rustudio_ios_init_bridge() {
    RustudioIosBridge.shared.install()
}

@_cdecl("rustudio_ios_free_str")
public func rustudio_ios_free_str(_ ptr: UnsafeMutablePointer<CChar>?) {
    if let ptr {
        free(ptr)
    }
}

@_cdecl("rustudio_ios_safe_insets")
public func rustudio_ios_safe_insets(_ outLtrb: UnsafeMutablePointer<Float>?) {
    guard let outLtrb else { return }
    let (l, t, r, b) = RustudioIosBridge.shared.safeInsets()
    outLtrb[0] = l
    outLtrb[1] = t
    outLtrb[2] = r
    outLtrb[3] = b
}

@_cdecl("rustudio_ios_ime_height")
public func rustudio_ios_ime_height() -> Float {
    RustudioIosBridge.shared.imeHeight()
}

@_cdecl("rustudio_ios_take_input_blurred")
public func rustudio_ios_take_input_blurred() -> Bool {
    RustudioIosBridge.shared.takeInputBlurred()
}

@_cdecl("rustudio_ios_show_keyboard")
public func rustudio_ios_show_keyboard() {
    RustudioIosBridge.shared.showKeyboard()
}

@_cdecl("rustudio_ios_hide_keyboard")
public func rustudio_ios_hide_keyboard() {
    RustudioIosBridge.shared.hideKeyboard()
}

@_cdecl("rustudio_ios_set_keyboard_accessory_hidden")
public func rustudio_ios_set_keyboard_accessory_hidden(_ hidden: Bool) {
    RustudioIosBridge.shared.setKeyboardAccessoryHidden(hidden)
}

@_cdecl("rustudio_ios_set_keyboard_autocorrect")
public func rustudio_ios_set_keyboard_autocorrect(_ enabled: Bool) {
    RustudioIosBridge.shared.setKeyboardAutocorrect(enabled)
}

@_cdecl("rustudio_ios_sync_text_selection")
public func rustudio_ios_sync_text_selection(_ jsonUtf8: UnsafePointer<CChar>?) {
    guard let jsonUtf8 else { return }
    RustudioIosBridge.shared.syncTextSelection(json: String(cString: jsonUtf8))
}

@_cdecl("rustudio_ios_clear_text_selection")
public func rustudio_ios_clear_text_selection() {
    RustudioIosBridge.shared.clearTextSelection()
}

@_cdecl("rustudio_ios_set_orientation")
public func rustudio_ios_set_orientation(_ mode: UInt8) {
    RustudioIosBridge.shared.setOrientation(mode: mode)
}

@_cdecl("rustudio_ios_haptic")
public func rustudio_ios_haptic(_ kind: UInt8) {
    RustudioIosBridge.shared.haptic(kind: kind)
}

@_cdecl("rustudio_ios_use_microphone")
public func rustudio_ios_use_microphone(_ on: Bool) -> Int32 {
    RustudioIosBridge.shared.useMicrophone(on)
}

@_cdecl("rustudio_ios_clipboard_set")
public func rustudio_ios_clipboard_set(_ text: UnsafePointer<CChar>?) {
    guard let text else { return }
    let s = String(cString: text)
    if Thread.isMainThread {
        UIPasteboard.general.string = s
    } else {
        DispatchQueue.main.async {
            UIPasteboard.general.string = s
        }
    }
}

@_cdecl("rustudio_ios_clipboard_get")
public func rustudio_ios_clipboard_get() -> UnsafeMutablePointer<CChar>? {
    dupCString(RustudioIosBridge.shared.readPasteboardText())
}

@_cdecl("rustudio_ios_share_text")
public func rustudio_ios_share_text(
    _ title: UnsafePointer<CChar>?,
    _ text: UnsafePointer<CChar>?
) -> Bool {
    let t = title.map { String(cString: $0) } ?? ""
    let b = text.map { String(cString: $0) } ?? ""
    return RustudioIosBridge.shared.shareText(title: t, text: b)
}

@_cdecl("rustudio_ios_open_url")
public func rustudio_ios_open_url(_ url: UnsafePointer<CChar>?) {
    guard let url else { return }
    RustudioIosBridge.shared.openURL(String(cString: url))
}

@_cdecl("rustudio_ios_low_memory")
public func rustudio_ios_low_memory() -> Bool {
    RustudioIosBridge.shared.lowMemory()
}

@_cdecl("rustudio_ios_take_memory_warning")
public func rustudio_ios_take_memory_warning() -> Bool {
    RustudioIosBridge.shared.takeMemoryWarning()
}

@_cdecl("rustudio_ios_memory_stats")
public func rustudio_ios_memory_stats(
    _ outFootprintMb: UnsafeMutablePointer<UInt64>?,
    _ outAvailMb: UnsafeMutablePointer<UInt64>?
) {
    var info = task_vm_info_data_t()
    var count = mach_msg_type_number_t(
        MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<integer_t>.size
    )
    let kr = withUnsafeMutablePointer(to: &info) { ptr in
        ptr.withMemoryRebound(to: integer_t.self, capacity: Int(count)) { intPtr in
            task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), intPtr, &count)
        }
    }
    let footprintBytes: UInt64 = (kr == KERN_SUCCESS) ? UInt64(info.phys_footprint) : 0
    let availBytes = UInt64(os_proc_available_memory())
    outFootprintMb?.pointee = footprintBytes >> 20
    outAvailMb?.pointee = availBytes >> 20
}

private let cachedMetalDevice: MTLDevice? = MTLCreateSystemDefaultDevice()

@_cdecl("rustudio_ios_memory_breakdown")
public func rustudio_ios_memory_breakdown(
    _ outHeapUsedMb: UnsafeMutablePointer<UInt64>?,
    _ outHeapAllocMb: UnsafeMutablePointer<UInt64>?,
    _ outMetalMb: UnsafeMutablePointer<UInt64>?
) {
    var stats = malloc_statistics_t()
    malloc_zone_statistics(nil, &stats)
    outHeapUsedMb?.pointee = UInt64(stats.size_in_use) >> 20
    outHeapAllocMb?.pointee = UInt64(stats.size_allocated) >> 20
    let metalBytes = UInt64(cachedMetalDevice?.currentAllocatedSize ?? 0)
    outMetalMb?.pointee = metalBytes >> 20
}

@_cdecl("rustudio_ios_take_pending_open_url")
public func rustudio_ios_take_pending_open_url() -> UnsafeMutablePointer<CChar>? {
    dupCString(RustudioIosBridge.shared.takePendingOpenPath())
}

@_cdecl("rustudio_ios_file_dialog")
public func rustudio_ios_file_dialog(
    _ mode: UInt8,
    _ title: UnsafePointer<CChar>?,
    _ defaultName: UnsafePointer<CChar>?,
    _ extensionsCsv: UnsafePointer<CChar>?
) -> UnsafeMutablePointer<CChar>? {
    let t = title.map { String(cString: $0) } ?? ""
    let n = defaultName.map { String(cString: $0) } ?? ""
    let e = extensionsCsv.map { String(cString: $0) } ?? ""
    return dupCString(RustudioIosBridge.shared.runFileDialog(
        mode: mode,
        title: t,
        defaultName: n,
        extensionsCsv: e
    ))
}

@_cdecl("rustudio_ios_alert")
public func rustudio_ios_alert(
    _ title: UnsafePointer<CChar>?,
    _ body: UnsafePointer<CChar>?
) {
    let t = title.map { String(cString: $0) } ?? "Rustudio"
    let b = body.map { String(cString: $0) } ?? ""
    RustudioIosBridge.shared.presentAlert(title: t, body: b)
}

@_cdecl("rustudio_ios_fallback_fonts")
public func rustudio_ios_fallback_fonts() -> UnsafeMutablePointer<CChar>? {
    // Keep only lightweight single-face symbol/script fallbacks on iOS.
    // Loading multi-face CJK `.ttc` collections (PingFang/Hiragino/AppleSDGothicNeo)
    // and SFUI into Rust's leaked font Vec adds ~145 MiB of permanent heap at boot
    // and pushes large places into repeated Jetsam memory warnings.
    let fontNames = [
        "AppleSymbols",
        "STIXGeneral-Regular",
        "GeezaPro",
        "Thonburi",
        "DevanagariSangamMN",
        "KohinoorBangla-Regular",
        "ArialHebrew",
    ]
    let maxSingleBytes: UInt64 = 6 * 1024 * 1024
    let maxTotalBytes: UInt64 = 8 * 1024 * 1024
    var totalBytes: UInt64 = 0
    var found: [String] = []
    let fm = FileManager.default

    func tryAdd(_ path: String) {
        guard !path.isEmpty, !found.contains(path) else { return }
        let ext = URL(fileURLWithPath: path).pathExtension.lowercased()
        guard ext != "ttc" && ext != "otc" else { return }
        guard let attrs = try? fm.attributesOfItem(atPath: path),
              let size = attrs[.size] as? UInt64,
              size > 0,
              size <= maxSingleBytes,
              totalBytes + size <= maxTotalBytes
        else { return }
        totalBytes += size
        found.append(path)
    }

    for name in fontNames {
        let wanted = CTFontDescriptorCreateWithNameAndSize(name as CFString, 12.0)
        guard let matched = CTFontDescriptorCreateMatchingFontDescriptor(wanted, nil),
              let urlObj = CTFontDescriptorCopyAttribute(matched, kCTFontURLAttribute),
              let url = urlObj as? URL
        else {
            continue
        }
        tryAdd(url.path)
    }
    tryAdd("/System/Library/Fonts/Core/AppleSymbols.ttf")
    return found.isEmpty ? nil : dupCString(found.joined(separator: "\n"))
}

@_cdecl("rustudio_ios_is_ipad")
public func rustudio_ios_is_ipad() -> Bool {
    RustudioIosBridge.shared.isIpad()
}

@_cdecl("rustudio_ios_has_hardware_keyboard")
public func rustudio_ios_has_hardware_keyboard() -> Bool {
    RustudioIosBridge.shared.hasHardwareKeyboard()
}

@_cdecl("rustudio_ios_modifier_flags")
public func rustudio_ios_modifier_flags() -> UInt32 {
    RustudioIosBridge.shared.currentModifierFlags()
}

@_cdecl("rustudio_ios_pop_input_event")
public func rustudio_ios_pop_input_event() -> UnsafeMutablePointer<CChar>? {
    dupCString(RustudioIosBridge.shared.popInputEvent())
}

@_cdecl("rustudio_ios_set_pointer_capture")
public func rustudio_ios_set_pointer_capture(_ capture: Bool) {
    RustudioIosBridge.shared.setPointerCapture(capture)
}

@_cdecl("rustudio_ios_set_input_wake_cb")
public func rustudio_ios_set_input_wake_cb(_ cb: (@convention(c) () -> Void)?) {
    RustudioIosBridge.shared.setInputWakeCallback(cb)
}

@_cdecl("rustudio_ios_set_objc_exception_cb")
public func rustudio_ios_set_objc_exception_cb(
    _ cb: (@convention(c) (UnsafePointer<CChar>, UnsafePointer<CChar>, UnsafePointer<CChar>) -> Void)?
) {
    RustudioIosBridge.shared.setObjcExceptionCallback(cb)
}

@_cdecl("rustudio_ios_set_export_cb")
public func rustudio_ios_set_export_cb(
    _ cb: (@convention(c) (UnsafePointer<CChar>, Int32, UnsafePointer<CChar>?) -> Void)?
) {
    RustudioIosBridge.shared.setExportCallback(cb)
}

@_cdecl("rustudio_ios_set_thermal_cb")
public func rustudio_ios_set_thermal_cb(_ cb: (@convention(c) (Int32, Bool) -> Void)?) {
    RustudioIosBridge.shared.setThermalCallback(cb)
}

@_cdecl("rustudio_ios_thermal_state")
public func rustudio_ios_thermal_state() -> Int32 {
    RustudioIosBridge.shared.currentThermalState()
}

@_cdecl("rustudio_ios_low_power_mode")
public func rustudio_ios_low_power_mode() -> Bool {
    RustudioIosBridge.shared.isLowPowerModeEnabled()
}

// NetService callbacks are scheduled on the main run loop. Rust only reads
// an immutable JSON snapshot from its render thread.
private final class DeviceBrowser: NSObject, NetServiceBrowserDelegate, NetServiceDelegate {
    static let shared = DeviceBrowser()
    private var request: NetService?
    private var browseFailed = false
    private var requestFailed = false

    func requestConnection(port: UInt16, target: String, invite: String) {
        request?.stop()
        request = nil
        requestFailed = false
        publish()
        guard port != 0 else { return }
        let service = NetService(domain: "local.", type: "_rustudio-join._udp.",
                                 name: "Rustudio-\(UUID().uuidString)", port: Int32(port))
        request = service
        service.delegate = self
        service.setTXTRecord(NetService.data(fromTXTRecord: [
            "target": Data(target.utf8), "lobby": Data(invite.utf8)
        ]))
        // QUIC already owns the socket. Bonjour only publishes its address.
        service.publish()
    }

    private var browser: NetServiceBrowser?
    private var services: [String: NetService] = [:]
    private var results: [String: [String: Any]] = [:]
    private let lock = NSLock()
    private var snapshot = "[]"

    func read() -> String {
        lock.lock()
        defer { lock.unlock() }
        return snapshot
    }

    private func publish() {
        let failed = browseFailed || requestFailed
        let data = failed ? nil : (try? JSONSerialization.data(withJSONObject: Array(results.values)))
        lock.lock()
        snapshot = failed ? "error" : (data.flatMap { String(data: $0, encoding: .utf8) } ?? "[]")
        lock.unlock()
    }

    func browse(_ on: Bool) {
        browser?.stop()
        browser = nil
        services.values.forEach { $0.stop() }
        services.removeAll()
        results.removeAll()
        browseFailed = false
        publish()
        guard on else { return }
        let b = NetServiceBrowser()
        browser = b
        b.delegate = self
        b.searchForServices(ofType: "_rustudio._udp.", inDomain: "local.")
    }

    func netServiceBrowser(_ sender: NetServiceBrowser, didNotSearch errorDict: [String: NSNumber]) {
        if sender === browser {
            browseFailed = true
            publish()
        }
    }

    func netServiceBrowser(_ sender: NetServiceBrowser, didFind service: NetService, moreComing: Bool) {
        guard sender === browser, services.count < 32 else { return }
        services[service.name] = service
        service.delegate = self
        service.resolve(withTimeout: 8)
    }

    func netServiceBrowser(_ sender: NetServiceBrowser, didRemove service: NetService, moreComing: Bool) {
        guard sender === browser else { return }
        services.removeValue(forKey: service.name)?.stop()
        results.removeValue(forKey: service.name)
        publish()
    }

    func netService(_ sender: NetService, didNotResolve errorDict: [String: NSNumber]) {
        if services[sender.name] === sender {
            services.removeValue(forKey: sender.name)?.stop()
        }
    }

    func netService(_ sender: NetService, didNotPublish errorDict: [String: NSNumber]) {
        if sender === request {
            request?.stop()
            request = nil
            requestFailed = true
            publish()
        }
    }

    private static func isPrivateIPv4(_ ip: UInt32) -> Bool {
        (ip & 0xFF00_0000) == 0x0A00_0000
            || (ip & 0xFFF0_0000) == 0xAC10_0000
            || (ip & 0xFFFF_0000) == 0xC0A8_0000
    }

    private static func isLinkLocalIPv4(_ ip: UInt32) -> Bool {
        (ip & 0xFFFF_0000) == 0xA9FE_0000
    }

    func netServiceDidResolveAddress(_ sender: NetService) {
        guard services[sender.name] === sender,
              sender.port >= 1024 && sender.port <= 65535,
              let txt = sender.txtRecordData(),
              let value = NetService.dictionary(fromTXTRecord: txt)["lobby"],
              let lobby = String(data: value, encoding: .utf8) else { return }
        var candidates: [(isPrivate: Bool, raw: UInt32, text: String)] = []
        var seen = Set<UInt32>()
        for data in sender.addresses ?? [] where data.count >= MemoryLayout<sockaddr_in>.size {
            var address = sockaddr_in()
            _ = withUnsafeMutableBytes(of: &address) { data.copyBytes(to: $0) }
            guard address.sin_family == AF_INET else { continue }
            let raw = UInt32(bigEndian: address.sin_addr.s_addr)
            let isPrivate = Self.isPrivateIPv4(raw)
            guard isPrivate || Self.isLinkLocalIPv4(raw), seen.insert(raw).inserted else { continue }
            var buf = [CChar](repeating: 0, count: Int(INET_ADDRSTRLEN))
            guard inet_ntop(AF_INET, &address.sin_addr, &buf, socklen_t(INET_ADDRSTRLEN)) != nil else { continue }
            candidates.append((isPrivate: isPrivate, raw: raw, text: String(cString: buf)))
        }
        guard !candidates.isEmpty else { return }
        candidates.sort { a, b in
            a.isPrivate != b.isPrivate ? a.isPrivate : a.raw < b.raw
        }
        let addrs = candidates.map { $0.text }
        results[sender.name] = [
            "name": sender.name,
            "addr": "\(addrs[0]):\(sender.port)",
            "addrs": addrs,
            "lobby": lobby
        ]
        publish()
    }
}

@_cdecl("rustudio_ios_browse_devices")
public func rustudioIosBrowseDevices(_ on: Bool) {
    DispatchQueue.main.async { DeviceBrowser.shared.browse(on) }
}

@_cdecl("rustudio_ios_nearby_devices")
public func rustudioIosNearbyDevices() -> UnsafeMutablePointer<CChar>? {
    strdup(DeviceBrowser.shared.read())
}

@_cdecl("rustudio_ios_device_request")
public func rustudioIosDeviceRequest(
    _ port: UInt16,
    _ target: UnsafePointer<CChar>?,
    _ invite: UnsafePointer<CChar>?
) {
    let editor = target.map { String(cString: $0) } ?? ""
    let key = invite.map { String(cString: $0) } ?? ""
    DispatchQueue.main.async {
        DeviceBrowser.shared.requestConnection(port: port, target: editor, invite: key)
    }
}

@_cdecl("rustudio_ios_update_browser")
public func rustudio_ios_update_browser(_ json: UnsafePointer<CChar>?) {
    let frame = json.map { String(cString: $0) } ?? ""
    func apply(_ attempt: Int) {
        if frame.isEmpty {
            BrowserPanel.shared.hide()
            return
        }
        guard let root = RustudioIosBridge.shared.activeWindow()?.rootViewController?.view else {
            if attempt < 40 {
                BrowserPanel.shared.deferUpdate(frame) { apply(attempt + 1) }
            }
            return
        }
        BrowserPanel.shared.update(frame, in: root)
    }
    DispatchQueue.main.async { apply(0) }
}

@_cdecl("rustudio_ios_browser_status")
public func rustudio_ios_browser_status() -> UnsafeMutablePointer<CChar>? {
    strdup(BrowserPanel.shared.status)
}
