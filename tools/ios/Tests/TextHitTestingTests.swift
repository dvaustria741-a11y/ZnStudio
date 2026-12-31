// Run from app/ with a host Swift compiler:
// swiftc tools/ios/Sources/TextHitTesting.swift tools/ios/Tests/TextHitTestingTests.swift -o /tmp/ios-taps && /tmp/ios-taps
import Foundation

@main
struct TextHitTestingTests {
    static func main() {
        let code = "function module.SelectAnyModel()"
        let line = SyncedTextRow(rect: CGRect(x: 20, y: 30, width: code.count * 4, height: 14),
                                 startUtf16: 10, endUtf16: 10 + code.count, endsWithNewline: true,
                                 xOffsets: (0...code.count).map { CGFloat(20 + $0 * 4) })
        let blank = SyncedTextRow(rect: CGRect(x: 20, y: 44, width: 0, height: 14),
                                  startUtf16: line.endUtf16 + 1, endUtf16: line.endUtf16 + 1,
                                  endsWithNewline: true, xOffsets: [20])
        let rows = [line, blank]
        precondition(rows.closestRow(to: CGPoint(x: 91, y: 43))?.startUtf16 == 10)
        precondition(rows.closestRow(to: CGPoint(x: 91, y: 45))?.startUtf16 == blank.startUtf16)
        precondition(blank.closestOffset(toX: 90) == blank.startUtf16)
        precondition(line.closestOffset(toX: -1) == line.startUtf16)
        precondition(line.closestOffset(toX: 500) == line.endUtf16)

        let doc = "123456789\n" + code + "\n\n"
        precondition(blank.characterRange(atX: 90, in: doc) == nil)
        precondition(line.characterRange(atX: 0, in: doc) == 10..<11)
        precondition(line.characterRange(atX: 23, in: doc) == 10..<11)
        precondition(line.characterRange(atX: 25, in: doc) == 11..<12)
        precondition(line.characterRange(atX: 500, in: doc) == (line.endUtf16 - 1)..<line.endUtf16)

        // Rapid adjacent taps are less than six points apart at this zoom.
        var taps = ScriptTapSequence()
        for i in 16...30 {
            let point = CGPoint(x: 20 + i * 4 + 1, y: 35)
            let offset = line.closestOffset(toX: point.x)
            precondition(offset == 10 + i)
            precondition(taps.register(offset: offset, point: point, time: Double(i) * 0.08) == 1)
        }
        let point = CGPoint(x: 140, y: 35)
        precondition(taps.register(offset: 40, point: point, time: 2.5) == 2)
        precondition(taps.register(offset: 40, point: point, time: 2.6) == 3)
        precondition(taps.register(offset: 40, point: point, time: 2.7) == 1)
        precondition(taps.register(offset: 40, point: point, time: 3.1) == 1)
        precondition(taps.register(offset: 40, point: CGPoint(x: 200, y: 35), time: 3.2) == 1)

        // One step never extends to an unrelated line or splits a grapheme.
        let text = "a🚀e\u{301}\nend"
        let emojiRow = SyncedTextRow(rect: .zero, startUtf16: 0, endUtf16: 3,
                                     endsWithNewline: false, xOffsets: [0, 5, 5, 15])
        precondition(emojiRow.closestOffset(toX: 7) == 1)
        precondition(emojiRow.closestOffset(toX: 12) == 3)
        precondition(adjacentCharacter(in: text, at: 0, backwards: true) == nil)
        precondition(adjacentCharacter(in: text, at: 1, backwards: false) == 1..<3)
        precondition(adjacentCharacter(in: text, at: 3, backwards: true) == 1..<3)
        precondition(adjacentCharacter(in: text, at: 3, backwards: false) == 3..<5)
        precondition(adjacentCharacter(in: text, at: 6, backwards: true) == 5..<6)
        precondition(adjacentCharacter(in: text, at: text.utf16.count, backwards: false) == nil)
        print("Script tap and UTF-16 selection checks passed")
    }
}
