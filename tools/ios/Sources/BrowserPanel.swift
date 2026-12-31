import UIKit
import WebKit

/// One tab per editor. Keep the page, selection and history when another
/// drawer covers it. WebKit owns all site data and text input.
final class BrowserPanel: NSObject, WKNavigationDelegate, WKUIDelegate {
    static let shared = BrowserPanel()
    private var page: WKWebView?
    private var popup: WKWebView?
    private var popupBar: UIView?
    private var observation: NSKeyValueObservation?
    private var memoryObserver: NSObjectProtocol?
    private let lock = NSLock()
    private var display = ""
    private var failed: URL?
    private var lastUrl: URL?
    private var pendingFrame: String?

    private override init() {
        super.init()
        memoryObserver = NotificationCenter.default.addObserver(
            forName: UIApplication.didReceiveMemoryWarningNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            guard let self, let page = self.page, page.isHidden else { return }
            self.teardownPage()
        }
    }

    var status: String {
        lock.lock()
        defer { lock.unlock() }
        return display
    }

    var isVisible: Bool {
        if let page, !page.isHidden { return true }
        if let popup, !popup.isHidden { return true }
        return false
    }

    private func publish(_ text: String) {
        lock.lock()
        display = text
        lock.unlock()
    }

    var hasFocus: Bool {
        func focused(_ view: UIView) -> Bool {
            view.isFirstResponder || view.subviews.contains(where: focused)
        }
        if let popup, !popup.isHidden, focused(popup) { return true }
        guard let page, !page.isHidden else { return false }
        return focused(page)
    }

    private struct Frame: Decodable {
        let rect: [CGFloat]
        let command: String
    }

    private static func mobileSafariUserAgent() -> String {
        let osVersion = UIDevice.current.systemVersion
        let osToken = osVersion.replacingOccurrences(of: ".", with: "_")
        if UIDevice.current.userInterfaceIdiom == .pad {
            return "Mozilla/5.0 (iPad; CPU OS \(osToken) like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/\(osVersion) Mobile/15E148 Safari/604.1"
        }
        return "Mozilla/5.0 (iPhone; CPU iPhone OS \(osToken) like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/\(osVersion) Mobile/15E148 Safari/604.1"
    }

    private static func isAllowedMainURL(_ url: URL?) -> Bool {
        guard let url, url.scheme?.lowercased() == "https",
              let host = url.host, !host.isEmpty else { return false }
        return true
    }

    private static func isAllowedSubframeURL(_ url: URL?) -> Bool {
        guard let url, let scheme = url.scheme?.lowercased() else { return false }
        switch scheme {
        case "https":
            return !(url.host?.isEmpty ?? true)
        case "about", "blob", "data":
            return true
        default:
            return false
        }
    }

    private static func isBenignNavigationError(_ error: Error) -> Bool {
        let nsError = error as NSError
        return nsError.code == NSURLErrorCancelled
            || (nsError.domain == "WebKitErrorDomain" && nsError.code == 102)
    }

    private func closePopup() {
        popup?.stopLoading()
        popup?.removeFromSuperview()
        popup = nil
        popupBar?.removeFromSuperview()
        popupBar = nil
    }

    @objc private func dismissPopupTapped() {
        closePopup()
    }

    private func layoutPopupIfPresent() {
        guard let page, let popup, let bar = popupBar else { return }
        let barHeight: CGFloat = 32
        let f = page.frame
        bar.frame = CGRect(x: f.minX, y: f.minY, width: f.width, height: barHeight)
        popup.frame = CGRect(
            x: f.minX,
            y: f.minY + barHeight,
            width: f.width,
            height: max(0, f.height - barHeight)
        )
    }

    private func teardownPage() {
        closePopup()
        observation?.invalidate()
        observation = nil
        page?.stopLoading()
        page?.removeFromSuperview()
        page = nil
    }

    func hide() {
        pendingFrame = nil
        // Preserve any active OAuth/SSO popup while an egui modal (such as
        // "Authorize MCP Client") temporarily covers the browser; hide it
        // alongside the main page and restore it on the next update().
        popup?.endEditing(true)
        popup?.isHidden = true
        popupBar?.isHidden = true
        page?.endEditing(true)
        if #available(iOS 15.0, *) {
            page?.pauseAllMediaPlayback(completionHandler: nil)
        }
        page?.isHidden = true
    }

    func deferUpdate(_ json: String, retry: @escaping () -> Void) {
        pendingFrame = json
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) { [weak self] in
            guard let self, self.pendingFrame == json else { return }
            retry()
        }
    }

    func update(_ json: String, in root: UIView) {
        pendingFrame = nil
        guard let f = try? JSONDecoder().decode(Frame.self, from: Data(json.utf8)), f.rect.count == 4 else {
            hide()
            return
        }
        var recreated = false
        let view: WKWebView
        if let existing = page {
            view = existing
        } else {
            let config = WKWebViewConfiguration()
            config.allowsInlineMediaPlayback = true
            let created = WKWebView(frame: .zero, configuration: config)
            created.navigationDelegate = self
            created.uiDelegate = self
            created.customUserAgent = Self.mobileSafariUserAgent()
            created.allowsBackForwardNavigationGestures = true
            created.scrollView.contentInsetAdjustmentBehavior = .never
            created.layer.cornerRadius = 8
            created.clipsToBounds = true
            observation = created.observe(\.url, options: [.new]) { [weak self] webView, _ in
                guard let self, self.failed == nil else { return }
                self.publish(webView.url?.host ?? "")
            }
            page = created
            view = created
            recreated = true
        }
        if view.superview !== root { root.addSubview(view) }
        root.bringSubviewToFront(view)
        let scale = root.window?.screen.scale ?? root.contentScaleFactor
        let r = f.rect.map { $0 / scale }
        view.frame = CGRect(x: r[0], y: r[1], width: r[2], height: r[3])
        view.isHidden = false
        if let bar = popupBar, let pop = popup {
            bar.isHidden = false
            pop.isHidden = false
            root.bringSubviewToFront(bar)
            root.bringSubviewToFront(pop)
            layoutPopupIfPresent()
        }
        switch f.command {
        case "back":
            if popup != nil { closePopup() } else { view.goBack() }
        case "forward":
            view.goForward()
        case "stop":
            view.stopLoading()
            let host = view.url?.host
            publish((host?.isEmpty == false ? host : nil) ?? "Stopped")
        case "reload":
            if let retryUrl = failed ?? (view.url == nil ? lastUrl : nil) {
                failed = nil
                view.load(URLRequest(url: retryUrl))
            } else {
                view.reload()
            }
        case "":
            if recreated, let resumeUrl = lastUrl {
                failed = nil
                view.load(URLRequest(url: resumeUrl))
            }
        default:
            if let url = URL(string: f.command), Self.isAllowedMainURL(url) {
                closePopup()
                failed = nil
                lastUrl = url
                view.load(URLRequest(url: url))
            }
        }
    }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        if action.targetFrame?.isMainFrame == false {
            decisionHandler(Self.isAllowedSubframeURL(action.request.url) ? .allow : .cancel)
        } else if !Self.isAllowedMainURL(action.request.url) {
            decisionHandler(.cancel)
        } else {
            decisionHandler(.allow)
        }
    }

    func webView(_ webView: WKWebView,
                 createWebViewWith configuration: WKWebViewConfiguration,
                 for navigationAction: WKNavigationAction,
                 windowFeatures: WKWindowFeatures) -> WKWebView? {
        guard let url = navigationAction.request.url, Self.isAllowedMainURL(url),
              let host = page?.superview else {
            return nil
        }
        // Preserve window.opener for OAuth / SSO popups by hosting a child WKWebView
        // with the WebKit-supplied configuration directly over the browser rect.
        closePopup()
        let bar = UIView(frame: .zero)
        bar.backgroundColor = UIColor(white: 0.12, alpha: 0.96)
        let close = UIButton(type: .system)
        close.setTitle("Close popup", for: .normal)
        close.setTitleColor(.white, for: .normal)
        close.titleLabel?.font = UIFont.systemFont(ofSize: 13, weight: .semibold)
        close.contentHorizontalAlignment = .left
        close.frame = CGRect(x: 10, y: 0, width: 120, height: 32)
        close.addTarget(self, action: #selector(dismissPopupTapped), for: .touchUpInside)
        bar.addSubview(close)

        let child = WKWebView(frame: .zero, configuration: configuration)
        child.navigationDelegate = self
        child.uiDelegate = self
        child.customUserAgent = Self.mobileSafariUserAgent()
        child.scrollView.contentInsetAdjustmentBehavior = .never
        child.layer.cornerRadius = 8
        child.clipsToBounds = true

        host.addSubview(bar)
        host.addSubview(child)
        popupBar = bar
        popup = child
        layoutPopupIfPresent()
        return child
    }

    func webViewDidClose(_ webView: WKWebView) {
        if webView === popup {
            closePopup()
        }
    }

    func webView(_ webView: WKWebView,
                 runJavaScriptAlertPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo,
                 completionHandler: @escaping () -> Void) {
        guard let vc = webView.window?.rootViewController else {
            completionHandler()
            return
        }
        let alert = UIAlertController(title: frame.securityOrigin.host, message: message, preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "OK", style: .default) { _ in completionHandler() })
        vc.present(alert, animated: true)
    }

    func webView(_ webView: WKWebView,
                 runJavaScriptConfirmPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo,
                 completionHandler: @escaping (Bool) -> Void) {
        guard let vc = webView.window?.rootViewController else {
            completionHandler(false)
            return
        }
        let alert = UIAlertController(title: frame.securityOrigin.host, message: message, preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel) { _ in completionHandler(false) })
        alert.addAction(UIAlertAction(title: "OK", style: .default) { _ in completionHandler(true) })
        vc.present(alert, animated: true)
    }

    func webView(_ webView: WKWebView, didStartProvisionalNavigation navigation: WKNavigation!) {
        guard webView === page else { return }
        failed = nil
        publish("")
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard webView === page else { return }
        failed = nil
        if Self.isAllowedMainURL(webView.url) {
            lastUrl = webView.url
        }
        publish(webView.url?.host ?? "")
    }

    private func restoreDisplayAfterCancel(_ webView: WKWebView) {
        guard webView === page, !webView.isLoading else { return }
        let host = webView.url?.host ?? lastUrl?.host
        publish((host?.isEmpty == false ? host : nil) ?? "Stopped")
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!,
                 withError error: Error) {
        if Self.isBenignNavigationError(error) {
            restoreDisplayAfterCancel(webView)
            return
        }
        guard webView === page else { return }
        let failingUrl = (error as NSError).userInfo[NSURLErrorFailingURLErrorKey] as? URL
        failed = Self.isAllowedMainURL(failingUrl) ? failingUrl : lastUrl
        publish("Couldn’t load page")
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!,
                 withError error: Error) {
        if Self.isBenignNavigationError(error) {
            restoreDisplayAfterCancel(webView)
            return
        }
        guard webView === page else { return }
        let failingUrl = (error as NSError).userInfo[NSURLErrorFailingURLErrorKey] as? URL ?? webView.url
        failed = Self.isAllowedMainURL(failingUrl) ? failingUrl : lastUrl
        publish("Couldn’t load page")
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        if webView === popup {
            closePopup()
            return
        }
        failed = Self.isAllowedMainURL(webView.url) ? webView.url : lastUrl
        publish("Reload page")
    }
}
