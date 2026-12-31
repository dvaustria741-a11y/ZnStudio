import Foundation

struct SyncedTextRow {
    let rect: CGRect
    let startUtf16: Int
    let endUtf16: Int
    let endsWithNewline: Bool
    let xOffsets: [CGFloat]

    func xForOffset(_ utf16Offset: Int) -> CGFloat {
        guard !xOffsets.isEmpty else { return rect.minX }
        let idx = max(0, min(xOffsets.count - 1, utf16Offset - startUtf16))
        return xOffsets[idx]
    }

    func closestOffset(toX x: CGFloat) -> Int {
        guard xOffsets.count > 1 else { return startUtf16 }
        // Binary search the monotonically non-decreasing glyph X positions.
        var lo = 0
        var hi = xOffsets.count - 1
        while lo < hi {
            let mid = (lo + hi) / 2
            if xOffsets[mid] < x {
                lo = mid + 1
            } else {
                hi = mid
            }
        }
        if lo > 0 && abs(x - xOffsets[lo - 1]) < abs(xOffsets[lo] - x) {
            lo -= 1
        }
        // Rust repeats the leading edge for both halves of a surrogate pair.
        while lo > 0 && xOffsets[lo - 1] == xOffsets[lo] { lo -= 1 }
        return startUtf16 + lo
    }

    // An insertion boundary can be on either side of the tapped glyph.
    // Clamp at the row edges so a margin tap never hits the previous newline.
    func characterRange(atX x: CGFloat, in text: String) -> Range<Int>? {
        guard startUtf16 < endUtf16 else { return nil }
        let offset = closestOffset(toX: x)
        let backwards = offset > startUtf16 && (offset == endUtf16 || x < xForOffset(offset))
        return adjacentCharacter(in: text, at: offset, backwards: backwards)
    }
}

extension Collection where Element == SyncedTextRow {
    func closestRow(to point: CGPoint) -> SyncedTextRow? {
        // Prefer the row containing the point even for mixed line heights.
        func distance(_ row: SyncedTextRow) -> CGFloat {
            Swift.max(0, row.rect.minY - point.y, point.y - row.rect.maxY)
        }
        return self.min { distance($0) < distance($1) }
    }
}

/// The range UIKit requests for a single step is one composed character,
/// measured in UTF-16 like the rest of UITextInput.
func adjacentCharacter(in text: String, at offset: Int, backwards: Bool) -> Range<Int>? {
    let string = text as NSString
    let index = backwards ? offset - 1 : offset
    guard index >= 0, index < string.length else { return nil }
    let range = string.rangeOfComposedCharacterSequence(at: index)
    return range.location..<NSMaxRange(range)
}

/// A second tap on a different letter is another placement, even if UIKit
/// considers both touches close enough to be a double tap.
struct ScriptTapSequence {
    private var lastOffset: Int?
    private var lastPoint = CGPoint.zero
    private var lastTime = -TimeInterval.infinity
    private var count = 0

    mutating func register(offset: Int, point: CGPoint, time: TimeInterval) -> Int {
        let repeats = lastOffset == offset && time - lastTime < 0.3
            && hypot(point.x - lastPoint.x, point.y - lastPoint.y) < 6
        count = repeats && count < 3 ? count + 1 : 1
        lastTime = time
        lastPoint = point
        lastOffset = offset
        return count
    }
}
