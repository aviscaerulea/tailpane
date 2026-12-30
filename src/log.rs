//! コマンドの出力を、画面へ渡す行に組み立てる処理。

use regex_lite::Regex;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// 1 行の最大文字数。超えた行はここで折り返し、改行のない出力でもメモリを一定に保つ。
pub const MAX_LINE_CHARS: usize = 4096;

const BLANK: (char, Style) = (
    ' ',
    Style {
        color: None,
        bold: false,
    },
);
const MESSAGE_COLOR: Color = Color(118, 118, 118);

/// 文字の見た目
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    pub color: Option<Color>,
    pub bold: bool,
}

/// 文字色
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color(pub u8, pub u8, pub u8);

/// 1 行分の文字と見た目
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Line {
    pub text: String,
    pub spans: Vec<Span>,
}

/// 同じ見た目が続く範囲。長さは UTF-16 の単位で数える。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub len: usize,
    pub style: Style,
}

impl Line {
    /// 1 つの見た目だけの行
    pub fn plain(text: &str, style: Style) -> Self {
        Self {
            text: text.into(),
            spans: vec![Span {
                len: text.encode_utf16().count(),
                style,
            }],
        }
    }

    /// tailpane からのメッセージの行
    pub fn message(text: &str) -> Self {
        let color = Some(MESSAGE_COLOR);
        Self::plain(text, Style { color, bold: false })
    }

    /// 行全体の太字への変更と、色の付いていない部分の色の変更
    fn embolden(&mut self, color: Option<Color>) {
        for span in &mut self.spans {
            span.style.bold = true;
            span.style.color = span.style.color.or(color);
        }
    }
}

/// 画面へ渡す変更
#[derive(Debug, Default)]
pub struct Changes {
    pub lines: VecDeque<Line>,
    pub tail: Line,
}

/// 画面へまだ渡していない行と、コマンドごとの書きかけの行（最後に変わったものが末尾）
#[derive(Default)]
struct Pending {
    lines: VecDeque<Line>,
    tails: Vec<(usize, Line)>,
}

/// 出力を受けるスレッドと画面の間の受け渡し口
pub struct Log {
    pending: Mutex<Pending>,
    streams: AtomicUsize,
    max_lines: usize,
    bold_pattern: Option<Regex>,
    bold_color: Option<Color>,
    notify: Box<dyn Fn() + Send + Sync>,
}

impl Log {
    /// 受け渡し口の作成
    /// 変更があるたびに `notify` を呼ぶ。画面へ渡す前の行も `max_lines` を超えたら古い順に捨てる。
    pub fn new(
        max_lines: usize,
        bold_pattern: Option<Regex>,
        bold_color: Option<Color>,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            pending: Mutex::default(),
            streams: AtomicUsize::new(0),
            max_lines,
            bold_pattern,
            bold_color,
            notify: Box::new(notify),
        }
    }

    /// 1 つのコマンドの出力の読み取りの開始
    /// 書きかけの行は、戻り値の `Stream` ごとに分けて持つ。
    pub fn open(&self) -> Stream {
        Stream {
            id: self.streams.fetch_add(1, Ordering::Relaxed),
            ..Stream::default()
        }
    }

    /// 完成した 1 行の追加
    pub fn push(&self, line: Line) {
        self.pending
            .lock()
            .unwrap()
            .append(vec![line], self.max_lines);
        (self.notify)();
    }

    /// 変更の取り出し
    /// 完成した行は取り出すと空になり、書きかけの行は次の取り出しでも同じ内容を返す。
    /// 書きかけの行が複数のコマンドにあれば、最後に変わったものを返す。
    /// `bold_pattern` に合う行は、全体を太字にし、色の付いていない部分を `bold_color` にして返す。
    pub fn take(&self) -> Changes {
        let mut pending = self.pending.lock().unwrap();
        let tail = pending
            .tails
            .last()
            .map(|(_, tail)| tail.clone())
            .unwrap_or_default();
        let lines = std::mem::take(&mut pending.lines);
        drop(pending);
        let mut changes = Changes { lines, tail };
        if let Some(pattern) = &self.bold_pattern {
            let lines = changes.lines.iter_mut().chain([&mut changes.tail]);
            lines
                .filter(|line| pattern.is_match(&line.text))
                .for_each(|line| line.embolden(self.bold_color));
        }
        changes
    }

    /// 完成した行の追加と、そのコマンドの書きかけの行の差し替え
    fn update(&self, stream: usize, lines: Vec<Line>, tail: Line) {
        let mut pending = self.pending.lock().unwrap();
        pending.append(lines, self.max_lines);
        pending.tails.retain(|(id, _)| *id != stream);
        if !tail.text.is_empty() {
            pending.tails.push((stream, tail));
        }
        drop(pending);
        (self.notify)();
    }
}

impl Pending {
    /// 行の追加と、上限を超えた古い行の破棄
    fn append(&mut self, lines: Vec<Line>, max_lines: usize) {
        self.lines.extend(lines);
        let excess = self.lines.len().saturating_sub(max_lines);
        self.lines.drain(..excess);
    }
}

/// 1 つのコマンドの出力の解釈
/// 色指定、行頭復帰、行の消去を反映し、ほかの制御文字（タブを除く）は捨てる。`Log::open` で作る。
#[derive(Default)]
pub struct Stream {
    id: usize,
    bytes: Vec<u8>,
    cells: Vec<(char, Style)>,
    cursor: usize,
    style: Style,
    escape: Escape,
}

/// エスケープシーケンスの読み取り位置
#[derive(Default)]
enum Escape {
    #[default]
    None,
    Start,
    Intermediate,
    Csi(String),
    Text,
}

impl Stream {
    /// 出力の続きの解釈
    pub fn feed(&mut self, bytes: &[u8], log: &Log) {
        self.bytes.extend_from_slice(bytes);
        let bytes = std::mem::take(&mut self.bytes);
        let mut lines = Vec::new();
        let mut rest = bytes.as_slice();
        loop {
            match std::str::from_utf8(rest) {
                Ok(text) => {
                    self.read(text, &mut lines);
                    break;
                }
                Err(error) => {
                    let (valid, invalid) = rest.split_at(error.valid_up_to());
                    self.read(&String::from_utf8_lossy(valid), &mut lines);
                    let Some(len) = error.error_len() else {
                        self.bytes = invalid.to_vec();
                        break;
                    };
                    self.read("\u{fffd}", &mut lines);
                    rest = &invalid[len..];
                }
            }
        }
        log.update(self.id, lines, to_line(&self.cells));
    }

    /// 出力の終わり
    /// 改行で終わっていない行を、完成した行として渡す。
    pub fn finish(mut self, log: &Log) {
        let mut lines = Vec::new();
        if !self.bytes.is_empty() {
            self.read("\u{fffd}", &mut lines);
        }
        if !self.cells.is_empty() {
            lines.push(to_line(&self.cells));
        }
        log.update(self.id, lines, Line::default());
    }

    /// 文字列の解釈
    fn read(&mut self, text: &str, lines: &mut Vec<Line>) {
        for c in text.chars() {
            match std::mem::take(&mut self.escape) {
                Escape::None => self.put(c, lines),
                Escape::Start => match c {
                    '[' => self.escape = Escape::Csi(String::new()),
                    ']' | 'P' | 'X' | '^' | '_' => self.escape = Escape::Text,
                    '\x20'..='\x2f' => self.escape = Escape::Intermediate,
                    '\x30'..='\x7e' => {}
                    _ => self.put(c, lines),
                },
                Escape::Intermediate => match c {
                    '\x20'..='\x2f' => self.escape = Escape::Intermediate,
                    '\x30'..='\x7e' => {}
                    _ => self.put(c, lines),
                },
                Escape::Csi(mut params) => match c {
                    '\x40'..='\x7e' => self.control(c, &params),
                    '\x20'..='\x3f' => {
                        if params.len() < 64 {
                            params.push(c);
                        }
                        self.escape = Escape::Csi(params);
                    }
                    _ => self.put(c, lines),
                },
                Escape::Text => match c {
                    '\x07' => {}
                    '\x1b' => self.escape = Escape::Start,
                    '\n' => self.put(c, lines),
                    _ => self.escape = Escape::Text,
                },
            }
        }
    }

    /// 1 文字の書き込み
    fn put(&mut self, c: char, lines: &mut Vec<Line>) {
        match c {
            '\n' => self.complete(lines),
            '\r' => self.cursor = 0,
            '\x1b' => self.escape = Escape::Start,
            c if c.is_control() && c != '\t' => {}
            c => {
                if self.cursor == MAX_LINE_CHARS {
                    self.complete(lines);
                }
                self.cells.truncate(MAX_LINE_CHARS);
                match self.cells.get_mut(self.cursor) {
                    Some(cell) => *cell = (c, self.style),
                    None => {
                        self.cells.resize(self.cursor, BLANK);
                        self.cells.push((c, self.style));
                    }
                }
                self.cursor += 1;
            }
        }
    }

    /// 行の完成
    fn complete(&mut self, lines: &mut Vec<Line>) {
        lines.push(to_line(&self.cells));
        self.cells.clear();
        self.cursor = 0;
    }

    /// 制御シーケンスの反映
    fn control(&mut self, kind: char, params: &str) {
        match kind {
            'm' => self.set_style(params),
            'K' => self.erase(params),
            _ => {}
        }
    }

    /// 行の消去の反映
    fn erase(&mut self, params: &str) {
        match params {
            "" | "0" => self.cells.truncate(self.cursor),
            "1" if self.cursor + 1 < self.cells.len() => self.cells[..=self.cursor].fill(BLANK),
            "1" | "2" => self.cells.clear(),
            _ => {}
        }
    }

    /// 色と太字の指定の反映
    fn set_style(&mut self, params: &str) {
        if params.starts_with(['<', '=', '>', '?']) {
            return;
        }
        let mut codes = params.split(';');
        while let Some(code) = codes.next() {
            if code.contains(':') {
                self.style.color = colon_color(code).or(self.style.color);
                continue;
            }
            let Some(code) = number(code) else { continue };
            match code {
                0 => self.style = Style::default(),
                1 => self.style.bold = true,
                22 => self.style.bold = false,
                30..=37 => self.style.color = Some(palette(code - 30)),
                90..=97 => self.style.color = Some(palette(code - 90 + 8)),
                38 => self.style.color = extended(&mut codes).or(self.style.color),
                39 => self.style.color = None,
                48 | 58 => {
                    extended(&mut codes);
                }
                _ => {}
            }
        }
    }
}

/// 見た目の指定の引数の読み取り（空は 0 とみなす）
fn number(code: &str) -> Option<u8> {
    if code.is_empty() {
        return Some(0);
    }
    code.parse().ok()
}

/// セミコロン区切りの、256 色かフルカラーの指定の読み取り
fn extended<'a>(codes: &mut impl Iterator<Item = &'a str>) -> Option<Color> {
    match number(codes.next()?)? {
        5 => number(codes.next()?).map(palette),
        2 => {
            let [r, g, b] =
                [codes.next(), codes.next(), codes.next()].map(|code| code.and_then(number));
            Some(Color(r?, g?, b?))
        }
        _ => None,
    }
}

/// コロン区切りの、256 色かフルカラーの文字色の読み取り（文字色でなければ `None`）
fn colon_color(code: &str) -> Option<Color> {
    let parts: Vec<&str> = code.split(':').collect();
    match parts[..] {
        ["38", "5", index] => number(index).map(palette),
        ["38", "2", r, g, b] | ["38", "2", _, r, g, b, ..] => {
            Some(Color(number(r)?, number(g)?, number(b)?))
        }
        _ => None,
    }
}

/// 256 色の番号に当たる色（先頭の 16 色は Windows Terminal の Campbell 配色）
fn palette(index: u8) -> Color {
    const BASE: [Color; 16] = [
        Color(12, 12, 12),
        Color(197, 15, 31),
        Color(19, 161, 14),
        Color(193, 156, 0),
        Color(0, 55, 218),
        Color(136, 23, 152),
        Color(58, 150, 221),
        Color(204, 204, 204),
        Color(118, 118, 118),
        Color(231, 72, 86),
        Color(22, 198, 12),
        Color(249, 241, 165),
        Color(59, 120, 255),
        Color(180, 0, 158),
        Color(97, 214, 214),
        Color(242, 242, 242),
    ];
    let level = |n: u8| if n == 0 { 0 } else { 55 + n * 40 };
    match index {
        0..=15 => BASE[index as usize],
        16..=231 => {
            let n = index - 16;
            Color(level(n / 36), level(n / 6 % 6), level(n % 6))
        }
        _ => {
            let gray = 8 + (index - 232) * 10;
            Color(gray, gray, gray)
        }
    }
}

/// 文字の並びから行を組み立てる処理
fn to_line(cells: &[(char, Style)]) -> Line {
    let mut line = Line::default();
    for &(c, style) in cells {
        line.text.push(c);
        match line.spans.last_mut() {
            Some(span) if span.style == style => span.len += c.len_utf16(),
            _ => line.spans.push(Span {
                len: c.len_utf16(),
                style,
            }),
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// 分けて届いた出力の解釈
    fn feed(chunks: &[&[u8]]) -> Changes {
        let log = Log::new(100, None, None, || {});
        let mut stream = log.open();
        for chunk in chunks {
            stream.feed(chunk, &log);
        }
        log.take()
    }

    /// 完成した行の文字
    fn texts(changes: &Changes) -> Vec<&str> {
        changes
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect()
    }

    #[test]
    fn out_1_改行で行に分け書きかけの行も渡す() {
        let changes = feed(&[b"one\r\ntwo\nthr", b"ee"]);
        assert_eq!(texts(&changes), ["one", "two"]);
        assert_eq!(changes.tail.text, "three");
    }

    #[test]
    fn out_2_文字の途中で分かれた出力と不正なバイトを読む() {
        let bytes = "あ\n".as_bytes();
        let changes = feed(&[&bytes[..1], &bytes[1..], b"x\xffy\n"]);
        assert_eq!(texts(&changes), ["あ", "x\u{fffd}y"]);
    }

    #[test]
    fn out_1_別のコマンドの出力と終了で書きかけの行を消さない() {
        let log = Log::new(100, None, None, || {});
        let (mut server, mut other) = (log.open(), log.open());
        server.feed(b"loading 45%", &log);
        other.feed(b"done\n", &log);
        assert_eq!(log.take().tail.text, "loading 45%");
        other.feed(b"bye", &log);
        assert_eq!(log.take().tail.text, "bye");
        other.finish(&log);
        assert_eq!(log.take().tail.text, "loading 45%");
    }

    #[test]
    fn out_1_終わりに書きかけの行を完成させる() {
        let log = Log::new(100, None, None, || {});
        let mut stream = log.open();
        stream.feed(b"last", &log);
        stream.finish(&log);
        let changes = log.take();
        assert_eq!(texts(&changes), ["last"]);
        assert_eq!(changes.tail, Line::default());
    }

    #[test]
    fn out_2_文字の途中で終わった出力を読めないバイトとして示す() {
        let cases: [(&[u8], &str); 2] = [(b"x\xe3", "x\u{fffd}"), (b"\xe3", "\u{fffd}")];
        for (bytes, expected) in cases {
            let log = Log::new(100, None, None, || {});
            let mut stream = log.open();
            stream.feed(bytes, &log);
            stream.finish(&log);
            assert_eq!(texts(&log.take()), [expected]);
        }
    }

    #[test]
    fn out_3_上限を超えた行を古い順に捨てる() {
        let log = Log::new(3, None, None, || {});
        let mut stream = log.open();
        stream.feed(b"1\n2\n3\n4\n5\n", &log);
        assert_eq!(texts(&log.take()), ["3", "4", "5"]);
    }

    #[test]
    fn out_4_長すぎる行を折り返す() {
        let changes = feed(&[&vec![b'a'; MAX_LINE_CHARS + 10]]);
        assert_eq!(changes.lines[0].text.len(), MAX_LINE_CHARS);
        assert_eq!(changes.tail.text.len(), 10);
    }

    #[test]
    fn out_5_色と太字を反映する() {
        let changes = feed(&[b"\x1b[32mINFO\x1b[0m: \x1b[1", b";38;2;1;2;3mx\x1b[0m\n"]);
        let line = &changes.lines[0];
        assert_eq!(line.text, "INFO: x");
        assert_eq!(
            line.spans.iter().map(|s| s.len).collect::<Vec<_>>(),
            [4, 2, 1]
        );
        assert!(line.spans[0].style.color.is_some());
        assert_eq!(line.spans[1].style, Style::default());
        assert_eq!(
            line.spans[2].style,
            Style {
                color: Some(Color(1, 2, 3)),
                bold: true
            }
        );
    }

    #[test]
    fn out_5_背景色の指定を文字色と取り違えない() {
        let changes = feed(&[b"\x1b[48;5;196mx\x1b[38;5;196my\n"]);
        assert_eq!(changes.lines[0].spans[0].style.color, None);
        assert_eq!(
            changes.lines[0].spans[1].style.color,
            Some(Color(255, 0, 0))
        );
    }

    #[test]
    fn out_5_長さを_utf16_で数える() {
        let changes = feed(&["\x1b[31m😀\x1b[0mあ\n".as_bytes()]);
        assert_eq!(
            changes.lines[0]
                .spans
                .iter()
                .map(|s| s.len)
                .collect::<Vec<_>>(),
            [2, 1]
        );
    }

    /// 見た目の指定の後に続く文字の見た目
    fn style_after(sequence: &str) -> Style {
        feed(&[format!("{sequence}x").as_bytes()]).tail.spans[0].style
    }

    #[test]
    fn out_5_無関係な指定で色と太字を変えない() {
        for params in [
            "4:0",
            "4:1",
            "58;5;1",
            "58;2;1;1;1",
            "58:5:1",
            "48:5:1",
            ">4;1",
            "300",
            "38;2;300;1;1",
        ] {
            for (set, bold) in [("1;31", true), ("31", false)] {
                let style = style_after(&format!("\x1b[{set}m\x1b[{params}m"));
                let color = Some(palette(1));
                assert_eq!(style, Style { color, bold }, "{params}");
            }
        }
    }

    #[test]
    fn out_5_コロン区切りの文字色を読む() {
        for params in [
            "38:2::255:0:0",
            "38:2:0:255:0:0",
            "38:2:255:0:0",
            "38:5:196",
        ] {
            let color = Some(Color(255, 0, 0));
            let style = style_after(&format!("\x1b[{params}m"));
            assert_eq!(style, Style { color, bold: false }, "{params}");
        }
    }

    #[test]
    fn out_6_行頭復帰で上書きする() {
        assert_eq!(feed(&[b" 10%\r 25%\r100%"]).tail.text, "100%");
        assert_eq!(feed(&[b"abcdef\rXY"]).tail.text, "XYcdef");
        assert_eq!(feed(&[b"abcdef\r\x1b[KXY"]).tail.text, "XY");
    }

    #[test]
    fn out_6_行全体と行頭側を消去する() {
        let tail = |bytes: &[u8]| feed(&[bytes]).tail.text;
        assert_eq!(tail(b"Downloading 100%\r\x1b[2KDone"), "Done");
        assert_eq!(tail(b"Downloading 100%\x1b[2K\rDone"), "Done");
        assert_eq!(tail(b"abc\x1b[2KX"), "   X");
        assert_eq!(tail(b"abcdef\rXY\x1b[1K"), "   def");
        assert_eq!(tail(b"abc\x1b[1K\rX"), "X");
    }

    #[test]
    fn out_17_パターンに合う行だけを色を保って太字にする() {
        let log = Log::new(100, Some(Regex::new("^TTS:").unwrap()), None, || {});
        let mut stream = log.open();
        stream.feed(b"\x1b[32mTTS\x1b[0m: a\nx TTS: b\nTTS: c", &log);
        let changes = log.take();
        let bold = |line: &Line| line.spans.iter().map(|s| s.style.bold).collect::<Vec<_>>();
        assert_eq!(bold(&changes.lines[0]), [true, true]);
        assert!(changes.lines[0].spans[0].style.color.is_some());
        assert_eq!(bold(&changes.lines[1]), [false]);
        assert_eq!(bold(&changes.tail), [true]);
        stream.feed(b"\rXXX", &log);
        assert_eq!(bold(&log.take().tail), [false]);
    }

    #[test]
    fn out_18_太字にする行の色を変えサーバーが付けた色は残す() {
        let color = Color(255, 215, 95);
        let pattern = Some(Regex::new("^TTS:").unwrap());
        let log = Log::new(100, pattern, Some(color), || {});
        log.open().feed(b"\x1b[31mTTS\x1b[0m: a\nx\nTTS: c", &log);
        let changes = log.take();
        let colors = |line: &Line| line.spans.iter().map(|s| s.style.color).collect::<Vec<_>>();
        assert_eq!(colors(&changes.lines[0]), [Some(palette(1)), Some(color)]);
        assert_eq!(colors(&changes.lines[1]), [None]);
        assert_eq!(colors(&changes.tail), [Some(color)]);
    }

    #[test]
    fn out_7_ほかの制御文字を捨てる() {
        let changes = feed(&[b"\x1b]0;title\x07a\x07b\x1b[2Jc\td\x1b]8;;u\x1b\\e\n"]);
        assert_eq!(texts(&changes), ["abc\tde"]);
    }

    #[test]
    fn out_7_終端のない文字列の制御を改行で打ち切る() {
        let changes = feed(&[b"one\x1b]0;title\ntwo\n"]);
        assert_eq!(texts(&changes), ["one", "two"]);
    }

    #[test]
    fn out_7_途中で切れた制御の後の文字を残す() {
        let cases: [(&str, &[&str]); 8] = [
            ("a\x1b[3\nTraceback\n", &["a", "Traceback"]),
            ("a\x1b[3\x1b[0mb\n", &["ab"]),
            ("a\x1b[3\rb\n", &["b"]),
            ("a\x1b[3あ\n", &["aあ"]),
            ("a\x1b]0;t\x1b[31mb\n", &["ab"]),
            ("a\x1b]0;t\x1b\nb\n", &["a", "b"]),
            ("a\x1b\nb\n", &["a", "b"]),
            ("a\x1b\x1b[31mb\n", &["ab"]),
        ];
        for (text, expected) in cases {
            assert_eq!(texts(&feed(&[text.as_bytes()])), expected, "{text:?}");
        }
    }

    #[test]
    fn out_7_長いエスケープシーケンスと文字列の制御を捨てる() {
        let text = b"a\x1b(B\x1b[mb\x1bP1$r0m\x1b\\c\x1b_x\x1b\\d\x1b^x\x1b\\e\x1bXx\x1b\\f\x1b([g\x1b(\nh\n";
        assert_eq!(texts(&feed(&[text])), ["abcdefg", "h"]);
        let chunks: Vec<&[u8]> = text.chunks(1).collect();
        assert_eq!(texts(&feed(&chunks)), ["abcdefg", "h"]);
    }

    #[test]
    fn 変更があると知らせる() {
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let log = Log::new(10, None, None, move || {
            seen.fetch_add(1, Ordering::Relaxed);
        });
        log.push(Line::plain("x", Style::default()));
        assert_eq!(count.load(Ordering::Relaxed), 1);
        assert_eq!(texts(&log.take()), ["x"]);
        assert!(log.take().lines.is_empty());
    }
}
