import SwiftUI
import UIKit

struct TerminalCanvas: UIViewRepresentable {
    @ObservedObject var model: SessionModel

    func makeUIView(context: Context) -> TerminalGrid {
        let view = TerminalGrid()
        view.model = model
        return view
    }
    func updateUIView(_ uiView: TerminalGrid, context: Context) {
        uiView.render(model.frame)
    }
}

private extension UIColor {
    convenience init(rgb: Int32) {
        self.init(red: CGFloat((rgb >> 16) & 255) / 255, green: CGFloat((rgb >> 8) & 255) / 255,
                  blue: CGFloat(rgb & 255) / 255, alpha: 1)
    }
}

final class TerminalGrid: UIView, UIKeyInput {
    weak var model: SessionModel?
    private var screen: TerminalFrame?
    private let regular = UIFont.monospacedSystemFont(ofSize: 13, weight: .regular)
    private let bold = UIFont.monospacedSystemFont(ofSize: 13, weight: .bold)
    private lazy var cell = ("M" as NSString).size(withAttributes: [.font: regular]).width
    private let inset: CGFloat = 10
    private let lineHeight: CGFloat = 18
    private var lastSize = CGSize.zero
    private var fit: DispatchWorkItem?
    private var remainder: CGFloat = 0

    override init(frame: CGRect) {
        super.init(frame: frame)
        isOpaque = true
        clipsToBounds = true
        backgroundColor = UIColor(rgb: 0x131419)
        contentMode = .redraw
        isAccessibilityElement = true
        accessibilityIdentifier = "ssh.grid"
        accessibilityLabel = "SSH 终端"
        accessibilityHint = "轻触输入，上下滑动查看输出"
        addGestureRecognizer(UITapGestureRecognizer(target: self, action: #selector(keyboard)))
        addGestureRecognizer(UIPanGestureRecognizer(target: self, action: #selector(pan(_:))))
    }
    required init?(coder: NSCoder) { fatalError("Use TerminalGrid()") }

    override func layoutSubviews() {
        super.layoutSubviews()
        guard bounds.size != lastSize, bounds.width > 0, bounds.height > 0 else { return }
        lastSize = bounds.size
        fit?.cancel()
        let change = DispatchWorkItem { [weak self] in
            guard let self else { return }
            let cols = max(10, min(500, Int((bounds.width - 2 * inset) / cell)))
            let rows = max(4, min(200, Int((bounds.height - 2 * inset) / lineHeight)))
            model?.session?.resize(cols: UInt16(cols), rows: UInt16(rows))
        }
        fit = change
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.1, execute: change)
    }

    func render(_ next: TerminalFrame?) {
        guard screen?.revision != next?.revision else { return }
        let entering = screen?.phase != .connected && next?.phase == .connected
        screen = next
        if entering { DispatchQueue.main.async { [weak self] in self?.keyboard() } }
        if next?.phase == .disconnected { resignFirstResponder() }
        accessibilityValue = next?.spans.suffix(90).map(\.text).joined(separator: " ")
        setNeedsDisplay()
    }

    override func draw(_ rect: CGRect) {
        guard let ctx = UIGraphicsGetCurrentContext() else { return }
        ctx.setFillColor(UIColor(rgb: 0x131419).cgColor)
        ctx.fill(rect)
        guard let screen else { return }
        for span in screen.spans {
            let x = inset + CGFloat(span.col) * cell
            let y = inset + CGFloat(span.row) * lineHeight
            if span.paper != 0x131419 {
                ctx.setFillColor(UIColor(rgb: span.paper).cgColor)
                ctx.fill(CGRect(x: x, y: y, width: CGFloat(span.width) * cell, height: lineHeight))
            }
            var attributes: [NSAttributedString.Key: Any] = [
                .font: span.bold ? bold : regular,
                .foregroundColor: UIColor(rgb: span.ink)
            ]
            if span.underline { attributes[.underlineStyle] = NSUnderlineStyle.single.rawValue }
            if span.italic { attributes[.obliqueness] = 0.15 }
            (span.text as NSString).draw(at: CGPoint(x: x, y: y + (lineHeight - regular.lineHeight) / 2),
                                         withAttributes: attributes)
        }
        if screen.cursorVisible {
            ctx.setFillColor(UIColor(rgb: 0xb1b6ff).cgColor)
            ctx.fill(CGRect(x: inset + CGFloat(screen.cursorCol) * cell,
                            y: inset + CGFloat(screen.cursorRow) * lineHeight + 1,
                            width: 1.6, height: lineHeight - 2))
        }
    }

    @objc private func keyboard() { if screen?.phase == .connected { becomeFirstResponder() } }
    @objc private func pan(_ gesture: UIPanGestureRecognizer) {
        if gesture.state == .began { remainder = 0 }
        let delta = gesture.translation(in: self).y
        gesture.setTranslation(.zero, in: self)
        remainder += delta / lineHeight
        let n = Int32(remainder)
        if n != 0 { model?.session?.scroll(lines: n); remainder -= CGFloat(n) }
    }
    override var canBecomeFirstResponder: Bool { screen?.phase == .connected }
    var hasText: Bool { true }
    var autocorrectionType: UITextAutocorrectionType = .no
    var autocapitalizationType: UITextAutocapitalizationType = .none
    var spellCheckingType: UITextSpellCheckingType = .no
    var smartQuotesType: UITextSmartQuotesType = .no
    var smartDashesType: UITextSmartDashesType = .no
    var smartInsertDeleteType: UITextSmartInsertDeleteType = .no
    var keyboardAppearance: UIKeyboardAppearance = .dark
    var keyboardType: UIKeyboardType = .default
    func insertText(_ text: String) {
        if text == "\n" || text == "\r" { model?.send { try $0.key(key: "enter") } }
        else if text.contains("\n") { model?.send { try $0.paste(text: text) } }
        else { model?.submit(text) }
    }
    func deleteBackward() { model?.send { try $0.key(key: "backspace") } }
    override func paste(_ sender: Any?) {
        if let text = UIPasteboard.general.string { model?.send { try $0.paste(text: text) } }
    }
    private let special = [
        UIKeyCommand.inputEscape: "esc", "\t": "tab", UIKeyCommand.inputUpArrow: "up",
        UIKeyCommand.inputDownArrow: "down", UIKeyCommand.inputLeftArrow: "left",
        UIKeyCommand.inputRightArrow: "right"
    ]
    override var keyCommands: [UIKeyCommand]? {
        let plain = special.keys.map { UIKeyCommand(input: $0, modifierFlags: [], action: #selector(hardware(_:))) }
        let control = "abcdefghijklmnopqrstuvwxyz".map {
            UIKeyCommand(input: String($0), modifierFlags: .control, action: #selector(hardware(_:)))
        }
        return (plain + control).map { $0.wantsPriorityOverSystemBehavior = true; return $0 }
    }
    @objc private func hardware(_ event: UIKeyCommand) {
        guard let key = event.input else { return }
        if let name = special[key] { model?.send { try $0.key(key: name) } }
        else if event.modifierFlags.contains(.control), let value = key.first?.asciiValue {
            model?.submit(String(UnicodeScalar(value & 31)))
        }
    }
}
