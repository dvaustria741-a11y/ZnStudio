//! Exact Roblox `HttpService:JSONEncode` number formatting (RapidJSON Grisu2)
//! and `HttpService:JSONDecode` parser + typed-object decoding (`{"m":null,"t":...}`).
//!
//! Derived from r-engine (Anime-Vanguards, <https://github.com/Anime-Vanguards/r-engine>),
//! `src/services/json.rs`: the Grisu2 number writer, the JSON parser and the
//! typed-object decoding. Copyright 2026 The r-engine authors, licensed
//! GPL-2.0-or-later and used here under GPL-3.0; adapted to rustudio's mlua
//! runtime and error helpers.

use mlua::{Lua, Value};

use crate::runtime::rt_err;

const NAN_JSON: &str = r#"{"m":null,"t":"numeric","v":"nan"}"#;
const INF_JSON: &str = r#"{"m":null,"t":"numeric","v":"inf"}"#;
const NEG_INF_JSON: &str = r#"{"m":null,"t":"numeric","v":"-inf"}"#;

const DECODE_PARSE_DEPTH: usize = 1024;
const DECODE_CONVERT_DEPTH: usize = 401;

pub(crate) fn write_json_number(value: f64, out: &mut String) {
    if value.is_nan() {
        return out.push_str(NAN_JSON);
    }
    if value.is_infinite() {
        return out.push_str(if value > 0.0 { INF_JSON } else { NEG_INF_JSON });
    }
    if value == 0.0 {
        return out.push_str(if value.is_sign_negative() { "-0" } else { "0" });
    }
    if value < 0.0 {
        out.push('-');
    }
    let mut digits = [0u8; 20];
    let (length, exponent) = grisu2(value.abs(), &mut digits);
    let digits = std::str::from_utf8(&digits[..length]).expect("ASCII digits");
    let (k, n) = (length as i32, length as i32 + exponent);
    if k <= n && n <= 21 {
        out.push_str(digits);
        out.extend(std::iter::repeat_n('0', (n - k) as usize));
    } else if 0 < n && n <= 21 {
        out.push_str(&digits[..n as usize]);
        out.push('.');
        out.push_str(&digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-n) as usize));
        out.push_str(digits);
    } else {
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push_str(&(n - 1).to_string());
    }
}

#[derive(Clone, Copy)]
struct DiyFp {
    f: u64,
    e: i32,
}

impl DiyFp {
    fn normalize(self) -> Self {
        let shift = self.f.leading_zeros();
        DiyFp { f: self.f << shift, e: self.e - shift as i32 }
    }

    fn multiply(self, other: Self) -> Self {
        let (a, b) = (self.f >> 32, self.f & 0xFFFF_FFFF);
        let (c, d) = (other.f >> 32, other.f & 0xFFFF_FFFF);
        let (ac, bc, ad, bd) = (a * c, b * c, a * d, b * d);
        let middle = (bd >> 32) + (ad & 0xFFFF_FFFF) + (bc & 0xFFFF_FFFF) + (1 << 31);
        DiyFp {
            f: ac + (ad >> 32) + (bc >> 32) + (middle >> 32),
            e: self.e + other.e + 64,
        }
    }
}

fn grisu2(value: f64, buffer: &mut [u8; 20]) -> (usize, i32) {
    let bits = value.to_bits();
    let biased = ((bits >> 52) & 0x7FF) as i32;
    let mantissa = bits & ((1 << 52) - 1);
    let (f, e) = if biased != 0 { (mantissa | (1 << 52), biased - 1075) } else { (mantissa, -1074) };
    let plus = DiyFp { f: (f << 1) + 1, e: e - 1 }.normalize();
    let mut minus = if f == 1 << 52 && biased > 1 {
        DiyFp { f: (f << 2) - 1, e: e - 2 }
    } else {
        DiyFp { f: (f << 1) - 1, e: e - 1 }
    };
    minus.f <<= minus.e - plus.e;
    minus.e = plus.e;
    let dk = f64::from(-61 - plus.e) * 0.301_029_995_663_981_14 + 347.0;
    let mut k = dk as i32;
    if dk - f64::from(k) > 0.0 {
        k += 1;
    }
    let index = ((k >> 3) + 1) as usize;
    let exponent = 348 - (index as i32) * 8;
    let (cf, ce) = CACHED_POWERS[index];
    let power = DiyFp { f: cf, e: i32::from(ce) };
    let w = DiyFp { f, e }.normalize().multiply(power);
    let mut upper = plus.multiply(power);
    let mut lower = minus.multiply(power);
    lower.f += 1;
    upper.f -= 1;
    digit_gen(w, upper, upper.f - lower.f, buffer, exponent)
}

const POW10: [u64; 20] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
    10_000_000_000,
    100_000_000_000,
    1_000_000_000_000,
    10_000_000_000_000,
    100_000_000_000_000,
    1_000_000_000_000_000,
    10_000_000_000_000_000,
    100_000_000_000_000_000,
    1_000_000_000_000_000_000,
    10_000_000_000_000_000_000,
];

fn digit_gen(w: DiyFp, upper: DiyFp, mut delta: u64, buffer: &mut [u8; 20], mut exponent: i32) -> (usize, i32) {
    let shift = (-upper.e) as u32;
    let one = 1u64 << shift;
    let wp_w = upper.f.wrapping_sub(w.f);
    let mut p1 = (upper.f >> shift) as u32;
    let mut p2 = upper.f & (one - 1);
    let mut kappa = if p1 == 0 { 0 } else { p1.ilog10() as i32 + 1 };
    let mut length = 0;
    while kappa > 0 {
        let divisor = POW10[(kappa - 1) as usize] as u32;
        let digit = p1 / divisor;
        p1 %= divisor;
        if digit != 0 || length > 0 {
            buffer[length] = b'0' + digit as u8;
            length += 1;
        }
        kappa -= 1;
        let rest = (u64::from(p1) << shift) + p2;
        if rest <= delta {
            grisu_round(buffer, length, delta, rest, POW10[kappa as usize] << shift, wp_w);
            return (length, exponent + kappa);
        }
    }
    loop {
        p2 = p2.wrapping_mul(10);
        delta = delta.wrapping_mul(10);
        let digit = (p2 >> shift) as u8;
        if digit != 0 || length > 0 {
            buffer[length] = b'0' + digit;
            length += 1;
        }
        p2 &= one - 1;
        kappa -= 1;
        if p2 < delta {
            exponent += kappa;
            let steps = (-kappa) as usize;
            let scale = if steps <= 8 { POW10[steps] } else { 0 };
            grisu_round(buffer, length, delta, p2, one, wp_w.wrapping_mul(scale));
            return (length, exponent);
        }
    }
}

fn grisu_round(buffer: &mut [u8; 20], length: usize, delta: u64, mut rest: u64, ten_kappa: u64, wp_w: u64) {
    while rest < wp_w
        && delta.wrapping_sub(rest) >= ten_kappa
        && (rest.wrapping_add(ten_kappa) < wp_w || wp_w.wrapping_sub(rest) > rest.wrapping_add(ten_kappa).wrapping_sub(wp_w))
    {
        buffer[length - 1] -= 1;
        rest = rest.wrapping_add(ten_kappa);
    }
}

const CACHED_POWERS: [(u64, i16); 87] = [
    (0xFA8FD5A0081C0288, -1220), (0xBAAEE17FA23EBF76, -1193), (0x8B16FB203055AC76, -1166),
    (0xCF42894A5DCE35EA, -1140), (0x9A6BB0AA55653B2D, -1113), (0xE61ACF033D1A45DF, -1087),
    (0xAB70FE17C79AC6CA, -1060), (0xFF77B1FCBEBCDC4F, -1034), (0xBE5691EF416BD60C, -1007), (0x8DD01FAD907FFC3C, -980),
    (0xD3515C2831559A83, -954), (0x9D71AC8FADA6C9B5, -927), (0xEA9C227723EE8BCB, -901), (0xAECC49914078536D, -874),
    (0x823C12795DB6CE57, -847), (0xC21094364DFB5637, -821), (0x9096EA6F3848984F, -794), (0xD77485CB25823AC7, -768),
    (0xA086CFCD97BF97F4, -741), (0xEF340A98172AACE5, -715), (0xB23867FB2A35B28E, -688), (0x84C8D4DFD2C63F3B, -661),
    (0xC5DD44271AD3CDBA, -635), (0x936B9FCEBB25C996, -608), (0xDBAC6C247D62A584, -582), (0xA3AB66580D5FDAF6, -555),
    (0xF3E2F893DEC3F126, -529), (0xB5B5ADA8AAFF80B8, -502), (0x87625F056C7C4A8B, -475), (0xC9BCFF6034C13053, -449),
    (0x964E858C91BA2655, -422), (0xDFF9772470297EBD, -396), (0xA6DFBD9FB8E5B88F, -369), (0xF8A95FCF88747D94, -343),
    (0xB94470938FA89BCF, -316), (0x8A08F0F8BF0F156B, -289), (0xCDB02555653131B6, -263), (0x993FE2C6D07B7FAC, -236),
    (0xE45C10C42A2B3B06, -210), (0xAA242499697392D3, -183), (0xFD87B5F28300CA0E, -157), (0xBCE5086492111AEB, -130),
    (0x8CBCCC096F5088CC, -103), (0xD1B71758E219652C, -77), (0x9C40000000000000, -50), (0xE8D4A51000000000, -24),
    (0xAD78EBC5AC620000, 3), (0x813F3978F8940984, 30), (0xC097CE7BC90715B3, 56), (0x8F7E32CE7BEA5C70, 83),
    (0xD5D238A4ABE98068, 109), (0x9F4F2726179A2245, 136), (0xED63A231D4C4FB27, 162), (0xB0DE65388CC8ADA8, 189),
    (0x83C7088E1AAB65DB, 216), (0xC45D1DF942711D9A, 242), (0x924D692CA61BE758, 269), (0xDA01EE641A708DEA, 295),
    (0xA26DA3999AEF774A, 322), (0xF209787BB47D6B85, 348), (0xB454E4A179DD1877, 375), (0x865B86925B9BC5C2, 402),
    (0xC83553C5C8965D3D, 428), (0x952AB45CFA97A0B3, 455), (0xDE469FBD99A05FE3, 481), (0xA59BC234DB398C25, 508),
    (0xF6C69A72A3989F5C, 534), (0xB7DCBF5354E9BECE, 561), (0x88FCF317F22241E2, 588), (0xCC20CE9BD35C78A5, 614),
    (0x98165AF37B2153DF, 641), (0xE2A0B5DC971F303A, 667), (0xA8D9D1535CE3B396, 694), (0xFB9B7CD9A4A7443C, 720),
    (0xBB764C4CA7A44410, 747), (0x8BAB8EEFB6409C1A, 774), (0xD01FEF10A657842C, 800), (0x9B10A4E5E9913129, 827),
    (0xE7109BFBA19C0C9D, 853), (0xAC2820D9623BF429, 880), (0x80444B5E7AA7CF85, 907), (0xBF21E44003ACDD2D, 933),
    (0x8E679C2F5E44FF8F, 960), (0xD433179D9C8CB841, 986), (0x9E19DB92B4E31BA9, 1013), (0xEB96BF6EBADF77D9, 1039),
    (0xAF87023B9BF0EE6B, 1066),
];

enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(Vec<u8>),
    Array(Vec<Json>),
    Object(Vec<(Vec<u8>, Json)>),
}

enum Typed {
    Number(f64),
    Buffer(Vec<u8>),
}

pub(crate) fn json_decode(lua: &Lua, text: &[u8]) -> mlua::Result<Value> {
    let mut parser = Parser { bytes: text, index: 0, deepest: 0 };
    parser.skip_whitespace();
    let value = parser.value().ok_or_else(|| rt_err("Can't parse JSON"))?;
    parser.skip_whitespace();
    if parser.index != text.len() {
        return Err(rt_err("Can't parse JSON"));
    }
    if parser.deepest > DECODE_CONVERT_DEPTH {
        return Err(rt_err("WebParser conversion stack overflow"));
    }
    to_lua(lua, value)
}

fn base64_strict(data: &[u8]) -> Option<Vec<u8>> {
    let body = data.strip_suffix(b"==").or_else(|| data.strip_suffix(b"=")).unwrap_or(data);
    let alphabet = |byte: &u8| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/');
    if data.len() % 4 != 0 || !body.iter().all(alphabet) {
        return None;
    }
    crate::runtime::domains::services::encoding::base64_decode(data)
}

fn typed(entries: &[(Vec<u8>, Json)]) -> Option<Result<Typed, &'static str>> {
    let first = |name: &[u8]| entries.iter().find(|(key, _)| key == name).map(|(_, value)| value);
    if !matches!(first(b"m"), Some(Json::Null)) {
        return None;
    }
    let text = |name: &[u8]| match first(name) {
        Some(Json::String(text)) => Some(text.as_slice()),
        _ => None,
    };
    Some(match text(b"t") {
        Some(b"numeric") => match text(b"v") {
            Some(b"inf") => Ok(Typed::Number(f64::INFINITY)),
            Some(b"-inf") => Ok(Typed::Number(f64::NEG_INFINITY)),
            Some(b"nan") => Ok(Typed::Number(f64::NAN)),
            _ => Err("Unknown numeric value"),
        },
        Some(b"buffer") => {
            if let Some(data) = text(b"base64") {
                base64_strict(data).map(Typed::Buffer).ok_or("invalid base64 data")
            } else if let Some(data) = text(b"zbase64") {
                base64_strict(data)
                    .and_then(|z| super::zstd_unbounded_frame(&z))
                    .map(Typed::Buffer)
                    .ok_or("invalid base64 data")
            } else {
                Err("invalid buffer node")
            }
        }
        _ => Err("Unknown engine type"),
    })
}

fn to_lua(lua: &Lua, value: Json) -> mlua::Result<Value> {
    Ok(match value {
        Json::Null => Value::Nil,
        Json::Bool(flag) => Value::Boolean(flag),
        Json::Number(number) => Value::Number(number),
        Json::String(bytes) => Value::String(lua.create_string(&bytes)?),
        Json::Array(items) => {
            let table = lua.create_table_with_capacity(items.len(), 0)?;
            for (index, item) in items.into_iter().enumerate() {
                if !matches!(item, Json::Null) {
                    table.raw_set(index + 1, to_lua(lua, item)?)?;
                }
            }
            Value::Table(table)
        }
        Json::Object(entries) => match typed(&entries) {
            Some(Ok(Typed::Number(number))) => Value::Number(number),
            Some(Ok(Typed::Buffer(bytes))) => Value::Buffer(lua.create_buffer(&bytes[..])?),
            Some(Err(message)) => return Err(rt_err(message)),
            None => {
                let table = lua.create_table_with_capacity(0, entries.len())?;
                for (key, item) in entries {
                    if !matches!(item, Json::Null) {
                        table.raw_set(lua.create_string(&key)?, to_lua(lua, item)?)?;
                    }
                }
                Value::Table(table)
            }
        },
    })
}

struct Parser<'a> {
    bytes: &'a [u8],
    index: usize,
    deepest: usize,
}

enum Open {
    Array(Vec<Json>),
    Object(Vec<(Vec<u8>, Json)>, Vec<u8>),
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.index).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.index += 1;
        }
    }

    fn literal(&mut self, word: &[u8], value: Json) -> Option<Json> {
        if self.bytes[self.index..].starts_with(word) {
            self.index += word.len();
            Some(value)
        } else {
            None
        }
    }

    fn value(&mut self) -> Option<Json> {
        let mut stack: Vec<Open> = Vec::new();
        loop {
            self.skip_whitespace();
            self.deepest = self.deepest.max(stack.len() + 1);
            let mut done = match self.peek()? {
                open @ (b'[' | b'{') => {
                    if stack.len() + 1 > DECODE_PARSE_DEPTH {
                        return None;
                    }
                    self.index += 1;
                    self.skip_whitespace();
                    let close = if open == b'[' { b']' } else { b'}' };
                    if self.peek() == Some(close) {
                        self.index += 1;
                        if open == b'[' { Json::Array(Vec::new()) } else { Json::Object(Vec::new()) }
                    } else if open == b'[' {
                        stack.push(Open::Array(Vec::new()));
                        continue;
                    } else {
                        let key = self.key()?;
                        stack.push(Open::Object(Vec::new(), key));
                        continue;
                    }
                }
                b'"' => Json::String(self.string()?),
                b't' => self.literal(b"true", Json::Bool(true))?,
                b'f' => self.literal(b"false", Json::Bool(false))?,
                b'n' => self.literal(b"null", Json::Null)?,
                b'-' | b'0'..=b'9' => self.number()?,
                _ => return None,
            };
            loop {
                let Some(open) = stack.last_mut() else { return Some(done) };
                self.skip_whitespace();
                let more = match open {
                    Open::Array(items) => {
                        items.push(done);
                        match self.peek()? {
                            b',' => true,
                            b']' => false,
                            _ => return None,
                        }
                    }
                    Open::Object(entries, key) => {
                        entries.push((std::mem::take(key), done));
                        match self.peek()? {
                            b',' => true,
                            b'}' => false,
                            _ => return None,
                        }
                    }
                };
                self.index += 1;
                if more {
                    if let Some(Open::Object(_, key)) = stack.last_mut() {
                        self.skip_whitespace();
                        let next = self.key()?;
                        *key = next;
                    }
                    break;
                }
                done = match stack.pop()? {
                    Open::Array(items) => Json::Array(items),
                    Open::Object(entries, _) => Json::Object(entries),
                };
            }
        }
    }

    fn key(&mut self) -> Option<Vec<u8>> {
        if self.peek()? != b'"' {
            return None;
        }
        let key = self.string()?;
        self.skip_whitespace();
        if self.peek()? != b':' {
            return None;
        }
        self.index += 1;
        Some(key)
    }

    fn hex4(&mut self) -> Option<u32> {
        let digits = self.bytes.get(self.index..self.index + 4)?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        self.index += 4;
        u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
    }

    fn string(&mut self) -> Option<Vec<u8>> {
        self.index += 1;
        let mut out = Vec::new();
        loop {
            let byte = self.peek()?;
            self.index += 1;
            match byte {
                b'"' => return Some(out),
                0..=0x1F => return None,
                b'\\' => {
                    let escape = self.peek()?;
                    self.index += 1;
                    match escape {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let first = self.hex4()?;
                            let code = match first {
                                0xD800..=0xDBFF => {
                                    if self.bytes.get(self.index..self.index + 2)? != b"\\u" {
                                        return None;
                                    }
                                    self.index += 2;
                                    let second = self.hex4()?;
                                    if !(0xDC00..=0xDFFF).contains(&second) {
                                        return None;
                                    }
                                    0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00)
                                }
                                0xDC00..=0xDFFF => return None,
                                code => code,
                            };
                            let mut encoded = [0u8; 4];
                            out.extend_from_slice(char::from_u32(code)?.encode_utf8(&mut encoded).as_bytes());
                        }
                        _ => return None,
                    }
                }
                other => out.push(other),
            }
        }
    }

    fn number(&mut self) -> Option<Json> {
        let start = self.index;
        if self.peek() == Some(b'-') {
            self.index += 1;
        }
        match self.peek()? {
            b'0' => self.index += 1,
            b'1'..=b'9' => self.digits(),
            _ => return None,
        }
        let mut integer = true;
        if self.peek() == Some(b'.') {
            integer = false;
            self.index += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return None;
            }
            self.digits();
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            integer = false;
            self.index += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.index += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return None;
            }
            self.digits();
        }
        let text = std::str::from_utf8(&self.bytes[start..self.index]).ok()?;
        let value: f64 = text.parse().ok()?;
        if value.is_infinite() {
            return None;
        }
        Some(Json::Number(if integer && value == 0.0 { 0.0 } else { value }))
    }

    fn digits(&mut self) {
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.index += 1;
        }
    }
}
