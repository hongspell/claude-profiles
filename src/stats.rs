//! 本机 Claude Code 会话记录里的用量：读、记账、汇总。
//!
//! Claude Code（桌面版的 Code 页、命令行、编辑器插件）把每个会话写成 `~/.claude/projects` 下的一个
//! `.jsonl`，一行一条。我们只读这些文件，用得着的是三种行：
//!
//!   `"type":"assistant"`    一条回答：什么时候、哪个模型、各类 token 多少
//!   `"type":"user"`         人说的一句话（工具的回话也是这个类型，要分开）
//!   `"type":"api-request"`  一次请求：里面的 `account` 是账号的一个不透明的记号
//!
//! 文件加起来有好几个 G，所以记一本账（[`Index`]）：每个文件读到了哪、每个会话每一刻钟用了多少。
//! 下次只读新长出来的部分。要看哪一段时间、怎么分，都从这本账里现算（[`Index::report`]）。
//!
//! 不联网；除了自己的那本账，什么都不写。

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// 账里的一格是多长时间。一刻钟：所有时区的整点、半点、三刻都落在格子的边上。
pub const SLOT_SECS: u64 = 900;
/// 一格里有多少分钟。
const SLOT_MINUTES: u64 = SLOT_SECS / 60;
/// 一轮之后这么多分钟内，这个会话算“在手上”。
const HAND_MINUTES: u64 = 10;
/// 账本文件的第一行。格式变了就换一个数，老的账本作废重记。
const HEADER: &str = "claude-profiles-stats 1";
/// 会话列表最多给这么多条。
const SESSION_LIMIT: usize = 200;

/// 各类 token。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tokens {
    /// 没走缓存的输入。
    pub input: u64,
    pub output: u64,
    /// 写进缓存的输入。
    pub cache_write: u64,
    /// 从缓存里读的输入。
    pub cache_read: u64,
}

impl Tokens {
    fn add(&mut self, other: Tokens) {
        self.input += other.input;
        self.output += other.output;
        self.cache_write += other.cache_write;
        self.cache_read += other.cache_read;
    }

    /// 输入里有百分之几是从缓存读的。没有输入就没有这个数。
    pub fn cache_hit(&self) -> Option<u8> {
        let all = self.input + self.cache_write + self.cache_read;
        (all > 0).then(|| (self.cache_read * 100 / all) as u8)
    }
}

/// 一堆东西加起来。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sum {
    pub tokens: Tokens,
    /// 回答的条数。
    pub replies: u64,
    /// 人说的话的条数。
    pub prompts: u64,
    /// 会话在手上的分钟数（几个会话同时在手就各算各的）。
    pub minutes: u64,
    pub sessions: u64,
}

impl Sum {
    fn add_cell(&mut self, cell: &Cell) {
        self.tokens.add(cell.tokens);
        self.replies += u64::from(cell.replies);
        self.prompts += u64::from(cell.prompts);
    }
}

// ───────────────────────── 读一行 ─────────────────────────

fn skip_space(bytes: &[u8], mut at: usize) -> usize {
    while matches!(bytes.get(at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        at += 1;
    }
    at
}

/// `at` 是一个字符串开头的引号；返回结尾的引号后面那个位置。
fn skip_string(bytes: &[u8], at: usize) -> Option<usize> {
    let mut i = at + 1;
    loop {
        match *bytes.get(i)? {
            b'"' => return Some(i + 1),
            b'\\' => i += 2,
            _ => i += 1,
        }
    }
}

/// 跳过从 `at` 开始的一个值，返回它后面那个位置。不递归：一行可以有几十兆、嵌得很深。
fn skip_value(bytes: &[u8], at: usize) -> Option<usize> {
    match *bytes.get(at)? {
        b'"' => skip_string(bytes, at),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut i = at;
            loop {
                match *bytes.get(i)? {
                    b'"' => {
                        i = skip_string(bytes, i)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i + 1);
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
        }
        _ => {
            let mut i = at;
            while let Some(byte) = bytes.get(i) {
                if matches!(byte, b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r') {
                    break;
                }
                i += 1;
            }
            Some(i)
        }
    }
}

/// 逐个看一个对象最外层的成员：名字和值（原样的一段）。`see` 说“不用再看了”就停。
/// 不是一个完整的对象就返回 `None`。
fn walk<'a>(object: &'a [u8], mut see: impl FnMut(&'a [u8], &'a [u8]) -> bool) -> Option<()> {
    let mut at = skip_space(object, 0);
    if *object.get(at)? != b'{' {
        return None;
    }
    at += 1;
    loop {
        at = skip_space(object, at);
        match *object.get(at)? {
            b'}' => return Some(()),
            b',' => {
                at += 1;
                continue;
            }
            b'"' => {}
            _ => return None,
        }
        let key_end = skip_string(object, at)?;
        let key = object.get(at + 1..key_end - 1)?;
        at = skip_space(object, key_end);
        if *object.get(at)? != b':' {
            return None;
        }
        at = skip_space(object, at + 1);
        let end = skip_value(object, at)?;
        if !see(key, object.get(at..end)?) {
            return Some(());
        }
        at = end;
    }
}

/// 从一个对象最外层取几个成员。
fn pick<'a, const N: usize>(object: &'a [u8], keys: [&str; N]) -> [Option<&'a [u8]>; N] {
    let mut found = [None; N];
    let mut left = N;
    let _ = walk(object, |key, value| {
        if let Some(index) = keys.iter().position(|wanted| wanted.as_bytes() == key)
            && found[index].replace(value).is_none()
        {
            left -= 1;
        }
        left > 0
    });
    found
}

/// 一个字符串值（带着两头的引号）换成它的内容。
fn text(raw: &[u8]) -> Option<String> {
    let inner = raw.strip_prefix(b"\"")?.strip_suffix(b"\"")?;
    if !inner.contains(&b'\\') {
        return std::str::from_utf8(inner).ok().map(str::to_owned);
    }
    let inner = std::str::from_utf8(inner).ok()?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            'b' => out.push('\u{8}'),
            'f' => out.push('\u{c}'),
            'u' => {
                let hex: String = chars.by_ref().take(4).collect();
                let code = u32::from_str_radix(&hex, 16).ok()?;
                // 成对的代理项不拼了：这里读的是路径、分支名、模型名，用不着。
                out.push(char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER));
            }
            other => out.push(other),
        }
    }
    Some(out)
}

fn number(raw: &[u8]) -> Option<u64> {
    std::str::from_utf8(raw).ok()?.parse().ok()
}

/// 一个记号的指纹：用来认“这条已经记过了”。要存进账本，所以自己算，不用标准库里每次不一样的那个。
fn fingerprint(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// 一行里我们用得着的东西。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    /// 一条回答。
    Reply {
        at_s: u64,
        mark: u64,
        model: String,
        tokens: Tokens,
    },
    /// 人说的一句话。
    Prompt { at_s: u64, mark: u64 },
    /// 这个文件接下来的请求是哪个账号发的。
    Account(String),
}

/// 一行是哪个会话的、在哪干的活。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Origin {
    session: String,
    cwd: String,
    branch: String,
    entry: String,
}

/// 读一行。不认识的、用不着的行返回 `None`。
fn read_line(line: &[u8]) -> Option<(Origin, Event)> {
    const KEYS: [&str; 12] = [
        "type",
        "timestamp",
        "sessionId",
        "message",
        "isSidechain",
        "isMeta",
        "toolUseResult",
        "cwd",
        "gitBranch",
        "entrypoint",
        "account",
        "uuid",
    ];
    let mut found: [Option<&[u8]>; 12] = [None; 12];
    let mut dull = false;
    walk(line, |key, value| {
        if let Some(index) = KEYS.iter().position(|wanted| wanted.as_bytes() == key) {
            found[index] = Some(value);
            // 别的类型的行（有的很大）不往下看了。
            if index == 0
                && !matches!(value, b"\"assistant\"" | b"\"user\"" | b"\"api-request\"")
            {
                dull = true;
                return false;
            }
        }
        true
    })?;
    if dull {
        return None;
    }
    let [
        kind,
        stamp,
        session,
        message,
        sidechain,
        meta,
        tool_result,
        cwd,
        branch,
        entry,
        account,
        uuid,
    ] = found;
    let words = |raw: Option<&[u8]>| raw.and_then(text).unwrap_or_default();
    let origin = Origin {
        session: text(session?)?,
        cwd: words(cwd),
        branch: words(branch),
        entry: words(entry),
    };
    let at_s = || Some(crate::usage::iso_ms(&text(stamp?)?)? / 1000);
    let event = match kind? {
        b"\"api-request\"" => Event::Account(text(account?)?),
        b"\"assistant\"" => {
            let [id, model, usage] = pick(message?, ["id", "model", "usage"]);
            let [input, output, cache_write, cache_read] = pick(
                usage?,
                [
                    "input_tokens",
                    "output_tokens",
                    "cache_creation_input_tokens",
                    "cache_read_input_tokens",
                ],
            );
            let count = |raw: Option<&[u8]>| raw.and_then(number).unwrap_or(0);
            let tokens = Tokens {
                input: count(input),
                output: count(output),
                cache_write: count(cache_write),
                cache_read: count(cache_read),
            };
            let model = text(model?)?;
            // 程序自己编的回答（出错时的那种）没有模型，也没花 token。
            if model.starts_with('<') {
                return None;
            }
            Event::Reply {
                at_s: at_s()?,
                mark: fingerprint(id?),
                model,
                tokens,
            }
        }
        b"\"user\"" => {
            if tool_result.is_some() || meta == Some(b"true") || sidechain == Some(b"true") {
                return None;
            }
            let [content] = pick(message?, ["content"]);
            let content = content?;
            let spoken = match content.first()? {
                // 后台任务报完成、命令的输出也是这个样子，不是人说的。
                b'"' => {
                    !content.starts_with(b"\"<task-notification")
                        && !content.starts_with(b"\"<local-command")
                }
                b'[' => {
                    let first = content.iter().position(|byte| *byte == b'{')?;
                    let [kind] = pick(content.get(first..)?, ["type"]);
                    kind != Some(b"\"tool_result\"")
                }
                _ => false,
            };
            if !spoken {
                return None;
            }
            Event::Prompt {
                at_s: at_s()?,
                mark: fingerprint(uuid?),
            }
        }
        _ => return None,
    };
    Some((origin, event))
}

// ───────────────────────── 账本 ─────────────────────────

/// 账里的一格：某个会话、某一刻钟、某个模型、某个账号记号。
type Key = (u32, u32, u16, u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Cell {
    tokens: Tokens,
    replies: u32,
    prompts: u32,
    /// 这一刻钟里哪几分钟有动静，一位一分钟。
    minutes: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Session {
    id: String,
    cwd: String,
    branch: String,
    entry: String,
}

/// 一个文件读到了哪。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Mark {
    offset: u64,
    /// 最后见到的账号记号（`accounts` 里的第几个）。接着读的时候，后面的回答还算它的。
    account: u16,
}

/// 读一趟的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Scan {
    /// 账有没有变。
    pub changed: bool,
    /// 这一趟读了多少字节。
    pub read: u64,
    /// 还剩多少字节没读（这一趟读够了数就先停）。
    pub left: u64,
}

/// 那本账。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Index {
    files: HashMap<PathBuf, Mark>,
    sessions: Vec<Session>,
    session_of: HashMap<String, u32>,
    /// 模型的名字。第 0 个是空的：人说的话记在它名下。
    models: Vec<String>,
    /// 账号的记号。第 0 个是空的：不知道是谁。
    accounts: Vec<String>,
    cells: HashMap<Key, Cell>,
    /// 记过的回答和话的指纹。会话接着聊、分叉的时候，老的行会被抄进新文件，不能再记一遍。
    seen: HashSet<u64>,
}

impl Default for Index {
    fn default() -> Self {
        Self {
            files: HashMap::new(),
            sessions: Vec::new(),
            session_of: HashMap::new(),
            models: vec![String::new()],
            accounts: vec![String::new()],
            cells: HashMap::new(),
            seen: HashSet::new(),
        }
    }
}

fn intern(list: &mut Vec<String>, name: &str) -> u16 {
    if let Some(index) = list.iter().position(|known| known == name) {
        return index as u16;
    }
    if list.len() >= usize::from(u16::MAX) {
        return 0;
    }
    list.push(name.to_owned());
    (list.len() - 1) as u16
}

/// 一棵目录树里所有的 `.jsonl`：路径、大小、改动时间。最多往下走五层。
fn transcripts(root: &Path) -> Vec<(PathBuf, u64, std::time::SystemTime)> {
    let mut found = Vec::new();
    let mut pending = vec![(root.to_path_buf(), 0u8)];
    while let Some((dir, depth)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if depth < 5 {
                    pending.push((path, depth + 1));
                }
            } else if kind.is_file()
                && path.extension().is_some_and(|ext| ext == "jsonl")
                && let Ok(meta) = entry.metadata()
            {
                let changed = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                found.push((path, meta.len(), changed));
            }
        }
    }
    found
}

impl Index {
    fn session(&mut self, origin: &Origin) -> u32 {
        let index = match self.session_of.get(&origin.session) {
            Some(index) => *index,
            None => {
                let index = self.sessions.len() as u32;
                self.sessions.push(Session {
                    id: origin.session.clone(),
                    ..Session::default()
                });
                self.session_of.insert(origin.session.clone(), index);
                index
            }
        };
        if let Some(session) = self.sessions.get_mut(index as usize) {
            for (known, fresh) in [
                (&mut session.cwd, &origin.cwd),
                (&mut session.branch, &origin.branch),
                (&mut session.entry, &origin.entry),
            ] {
                if known.is_empty() && !fresh.is_empty() {
                    known.clone_from(fresh);
                }
            }
        }
        index
    }

    /// 把一行记进账里。返回账有没有变。
    fn note(&mut self, mark: &mut Mark, origin: &Origin, event: Event) -> bool {
        let (at_s, id, model, tokens, prompt) = match event {
            Event::Account(key) => {
                mark.account = intern(&mut self.accounts, &key);
                return false;
            }
            Event::Reply {
                at_s,
                mark,
                model,
                tokens,
            } => (at_s, mark, intern(&mut self.models, &model), tokens, false),
            Event::Prompt { at_s, mark } => (at_s, mark, 0, Tokens::default(), true),
        };
        if !self.seen.insert(id) {
            return false;
        }
        let session = self.session(origin);
        let slot = (at_s / SLOT_SECS) as u32;
        let cell = self
            .cells
            .entry((session, slot, model, mark.account))
            .or_default();
        cell.tokens.add(tokens);
        if prompt {
            cell.prompts += 1;
        } else {
            cell.replies += 1;
        }
        cell.minutes |= 1 << (at_s % SLOT_SECS / 60);
        true
    }

    /// 从一个文件上次读到的地方接着读到末尾。只认写完整的行（结尾有换行）。
    fn read_file(&mut self, path: &Path, size: u64) -> io::Result<(bool, u64)> {
        let mut mark = self.files.get(path).copied().unwrap_or_default();
        // 文件比上次还短：被换过了，从头读。记过的行有指纹挡着，不会记两遍。
        if mark.offset > size {
            mark.offset = 0;
        }
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(mark.offset))?;
        let mut reader = BufReader::with_capacity(1 << 20, file);
        let mut line = Vec::new();
        let (mut changed, mut read) = (false, 0u64);
        loop {
            line.clear();
            let got = reader.read_until(b'\n', &mut line)?;
            if got == 0 || line.last() != Some(&b'\n') {
                break;
            }
            read += got as u64;
            if let Some((origin, event)) = read_line(&line) {
                changed |= self.note(&mut mark, &origin, event);
            }
        }
        mark.offset += read;
        self.files.insert(path.to_path_buf(), mark);
        Ok((changed || read > 0, read))
    }

    /// 把 `root` 下面新长出来的读进来，新改的文件先读。读够 `budget` 字节就先停，
    /// 剩下的下一趟接着读：头一回有好几个 G，这样可以一边读一边给人看已经读到的。
    pub fn scan(&mut self, root: &Path, budget: u64) -> Scan {
        let mut todo: Vec<_> = transcripts(root)
            .into_iter()
            .filter(|(path, size, _)| self.files.get(path).map(|mark| mark.offset) != Some(*size))
            .collect();
        todo.sort_by_key(|entry| std::cmp::Reverse(entry.2));
        let mut scan = Scan::default();
        for (path, size, _) in todo {
            let known = self.files.get(&path).map_or(0, |mark| mark.offset);
            let pending = size.saturating_sub(known);
            if scan.read >= budget {
                scan.left += pending;
                continue;
            }
            // 读不了的（没权限、刚被删）跳过，下一趟再试。
            if let Ok((changed, read)) = self.read_file(&path, size) {
                scan.changed |= changed;
                scan.read += read;
            }
        }
        scan
    }

    /// 账里最早和最晚的时刻（秒）。账是空的就没有。
    pub fn span(&self) -> Option<(u64, u64)> {
        let slots = self.cells.keys().map(|key| key.1);
        let first = slots.clone().min()?;
        let last = slots.max()?;
        Some((
            u64::from(first) * SLOT_SECS,
            (u64::from(last) + 1) * SLOT_SECS,
        ))
    }

    /// 写成一个文件。先写到旁边再换名字：写到一半断了，老的那本还在。
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let plain = |text: &str| !text.contains(['\t', '\n', '\r']);
        let mut out = Vec::new();
        writeln!(out, "{HEADER}")?;
        for model in self.models.iter().skip(1) {
            writeln!(out, "M\t{model}")?;
        }
        for account in self.accounts.iter().skip(1) {
            writeln!(out, "A\t{account}")?;
        }
        for session in &self.sessions {
            let field = |text: &str| if plain(text) { text.to_owned() } else { String::new() };
            writeln!(
                out,
                "S\t{}\t{}\t{}\t{}",
                field(&session.id),
                field(&session.entry),
                field(&session.branch),
                field(&session.cwd)
            )?;
        }
        for (file, mark) in &self.files {
            let name = file.to_string_lossy();
            // 名字写不进一行的文件不记：下次从头读，有指纹挡着。
            if plain(&name) && Path::new(name.as_ref()) == file {
                writeln!(out, "F\t{}\t{}\t{name}", mark.offset, mark.account)?;
            }
        }
        for ((session, slot, model, account), cell) in &self.cells {
            writeln!(
                out,
                "R\t{session}\t{slot}\t{model}\t{account}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                cell.tokens.input,
                cell.tokens.output,
                cell.tokens.cache_write,
                cell.tokens.cache_read,
                cell.replies,
                cell.prompts,
                cell.minutes
            )?;
        }
        for mark in &self.seen {
            writeln!(out, "H\t{mark:x}")?;
        }
        let beside = path.with_extension("new");
        std::fs::write(&beside, out)?;
        std::fs::rename(&beside, path)
    }

    /// 读回来。没有、读不懂、是老格式的，都当成一本空账（从头再记就是了）。
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        if lines.next()? != HEADER {
            return None;
        }
        let mut index = Self::default();
        for line in lines {
            let mut parts = line.split('\t');
            let kind = parts.next()?;
            let mut next = || parts.next();
            match kind {
                "M" => index.models.push(next()?.to_owned()),
                "A" => index.accounts.push(next()?.to_owned()),
                "S" => {
                    let session = Session {
                        id: next()?.to_owned(),
                        entry: next()?.to_owned(),
                        branch: next()?.to_owned(),
                        cwd: next()?.to_owned(),
                    };
                    index
                        .session_of
                        .insert(session.id.clone(), index.sessions.len() as u32);
                    index.sessions.push(session);
                }
                "F" => {
                    let mark = Mark {
                        offset: next()?.parse().ok()?,
                        account: next()?.parse().ok()?,
                    };
                    index.files.insert(PathBuf::from(next()?), mark);
                }
                "R" => {
                    let key = (
                        next()?.parse().ok()?,
                        next()?.parse().ok()?,
                        next()?.parse().ok()?,
                        next()?.parse().ok()?,
                    );
                    let cell = Cell {
                        tokens: Tokens {
                            input: next()?.parse().ok()?,
                            output: next()?.parse().ok()?,
                            cache_write: next()?.parse().ok()?,
                            cache_read: next()?.parse().ok()?,
                        },
                        replies: next()?.parse().ok()?,
                        prompts: next()?.parse().ok()?,
                        minutes: next()?.parse().ok()?,
                    };
                    index.cells.insert(key, cell);
                }
                "H" => {
                    index.seen.insert(u64::from_str_radix(next()?, 16).ok()?);
                }
                _ => return None,
            }
        }
        // 格子里指的会话、模型、账号都得在：不然这本账是坏的。
        let sound = index.cells.keys().all(|(session, _, model, account)| {
            (*session as usize) < index.sessions.len()
                && usize::from(*model) < index.models.len()
                && usize::from(*account) < index.accounts.len()
        });
        sound.then_some(index)
    }
}

// ───────────────────────── 汇总 ─────────────────────────

/// 哪些会话是哪个 profile 的。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Binding {
    /// profile 的个数。
    pub profiles: usize,
    /// 会话的记号 → 第几个 profile。
    pub by_session: HashMap<String, usize>,
}

/// 用量算在谁头上。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Owner {
    /// 第几个 profile。
    Profile(usize),
    /// 不在任何 profile 里的一个账号（第几个这样的账号，从 1 起）。
    Account(usize),
    /// 看不出是哪个账号的（老版本的记录里没有账号的记号）。
    Unknown,
}

/// 要看哪一段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    /// 从什么时候（秒）到什么时候（不含）。
    pub from_s: u64,
    pub to_s: u64,
    /// 本地时间比 UTC 快多少秒。
    pub zone_s: i64,
    /// 趋势图一根柱子多长：一小时、一天、一周。
    pub bar_s: u64,
}

/// 趋势图的一根柱子。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Bar {
    /// 这根柱子从什么时候开始（本地的钟面，写成秒）。
    pub local_s: i64,
    /// 各家各用了多少，和 [`Report::owners`] 一一对应。
    pub by_owner: Vec<Sum>,
    /// 至少有一个会话在手上的分钟数。
    pub active: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Project {
    pub name: String,
    pub path: String,
    pub sum: Sum,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSum {
    pub project: String,
    pub branch: String,
    /// [`Report::owners`] 里的第几个。
    pub owner: usize,
    /// 这一段里头一回和最后一回有动静的时刻（秒）。
    pub first_s: u64,
    pub last_s: u64,
    pub sum: Sum,
}

/// 一段时间的汇总。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Report {
    pub total: Sum,
    /// 至少有一个会话在手上的分钟数。
    pub active: u64,
    /// 同时有两个以上会话在手上的分钟数。
    pub parallel: u64,
    /// 最多同时有几个会话在手上。
    pub peak: u64,
    /// 正好有 1、2、3 个，和 4 个以上会话在手上的分钟数。
    pub depth: [u64; 4],
    /// 各家：profile 一个不落、照原来的顺序，后面是别的账号和看不出来的（有数才列）。
    pub owners: Vec<(Owner, Sum)>,
    pub bars: Vec<Bar>,
    /// 各个模型，用得多的在前。
    pub models: Vec<(String, Sum)>,
    /// 星期几（周一在前）的几点钟有多少分钟在干活。
    pub heat: [[u32; 24]; 7],
    /// 各个项目，用得多的在前。
    pub projects: Vec<Project>,
    /// 各个会话，最近的在前。
    pub sessions: Vec<SessionSum>,
}

/// 一个会话在哪个项目里：工作树算在它的主目录头上。返回（名字，路径）。
fn project_of(cwd: &str) -> (String, String) {
    let root = cwd
        .split_once("/.claude/worktrees/")
        .map_or(cwd, |(root, _)| root)
        .trim_end_matches('/');
    let name = root.rsplit('/').next().unwrap_or_default();
    if name.is_empty() {
        ("Unknown folder".to_owned(), String::new())
    } else {
        (name.to_owned(), root.to_owned())
    }
}

/// 一串有动静的分钟（排好序的）并成“在手上”的几段：每一分钟往后延 [`HAND_MINUTES`]，不过 `end`。
fn in_hand(minutes: &[u64], end: u64) -> Vec<(u64, u64)> {
    let mut spans: Vec<(u64, u64)> = Vec::new();
    for minute in minutes {
        let until = (minute + HAND_MINUTES).min(end);
        match spans.last_mut() {
            Some(last) if *minute <= last.1 => last.1 = last.1.max(until),
            _ => spans.push((*minute, until)),
        }
    }
    spans
}

impl Index {
    /// 每个账号记号算在谁头上：它名下只要有一个会话是某个 profile 的，就都算那个 profile 的。
    fn account_owners(&self, binding: &Binding) -> Vec<Option<Owner>> {
        let mut owners = vec![None; self.accounts.len()];
        for (session, _, _, account) in self.cells.keys() {
            if *account == 0 {
                continue;
            }
            let bound = self
                .sessions
                .get(*session as usize)
                .and_then(|session| binding.by_session.get(&session.id));
            if let (Some(profile), Some(slot)) = (bound, owners.get_mut(usize::from(*account))) {
                *slot = Some(Owner::Profile(*profile));
            }
        }
        // 剩下的记号各是一个“别的账号”，照出现的先后编号。
        let mut others = 0;
        for slot in owners.iter_mut().skip(1) {
            if slot.is_none() {
                others += 1;
                *slot = Some(Owner::Account(others));
            }
        }
        owners
    }

    /// 汇总一段时间。`only` 是只看哪一家的；不给就是全部。
    pub fn report(&self, range: Range, binding: &Binding, only: Option<Owner>) -> Report {
        let (from_slot, to_slot) = (range.from_s / SLOT_SECS, range.to_s.div_ceil(SLOT_SECS));
        let account_owners = self.account_owners(binding);
        // 子代理的文件里没有请求那种行，看不出账号：算在同一个会话别处见到的那个账号头上。
        let mut session_account: HashMap<u32, u16> = HashMap::new();
        for (session, _, _, account) in self.cells.keys() {
            if *account != 0 {
                session_account.insert(*session, *account);
            }
        }
        let owner_of = |session: u32, account: u16| {
            let account = if account == 0 {
                session_account.get(&session).copied().unwrap_or(0)
            } else {
                account
            };
            self.sessions
                .get(session as usize)
                .and_then(|session| binding.by_session.get(&session.id))
                .map(|profile| Owner::Profile(*profile))
                .or_else(|| account_owners.get(usize::from(account)).copied().flatten())
                .unwrap_or(Owner::Unknown)
        };

        // 柱子：照本地的钟面对齐。一周一根的话从周一开始（1970-01-01 是周四）。
        let bar_s = range.bar_s.max(SLOT_SECS) as i64;
        let anchor = if bar_s == 7 * 86_400 { 4 * 86_400 } else { 0 };
        let bar_of = |at_s: u64| (at_s as i64 + range.zone_s - anchor).div_euclid(bar_s);
        let first_bar = bar_of(range.from_s);
        let bar_count = if range.to_s > range.from_s {
            (bar_of(range.to_s - 1) - first_bar + 1).clamp(0, 4000) as usize
        } else {
            0
        };

        // 只看一家的时候，列出来的也只有它。
        let mut owners: HashMap<Owner, Sum> = match only {
            Some(owner) => HashMap::from([(owner, Sum::default())]),
            None => (0..binding.profiles)
                .map(|profile| (Owner::Profile(profile), Sum::default()))
                .collect(),
        };
        let mut bars: Vec<HashMap<Owner, Sum>> = vec![HashMap::new(); bar_count];
        let mut models: HashMap<u16, Sum> = HashMap::new();
        // 每个会话：谁的、合计、有动静的分钟。
        let mut sessions: HashMap<u32, (Owner, Sum, Vec<u64>)> = HashMap::new();
        let mut total = Sum::default();

        for ((session, slot, model, account), cell) in &self.cells {
            if u64::from(*slot) < from_slot || u64::from(*slot) >= to_slot {
                continue;
            }
            let owner = owner_of(*session, *account);
            if only.is_some_and(|only| only != owner) {
                continue;
            }
            total.add_cell(cell);
            owners.entry(owner).or_default().add_cell(cell);
            let bar = (bar_of(u64::from(*slot) * SLOT_SECS) - first_bar) as usize;
            if let Some(bar) = bars.get_mut(bar) {
                bar.entry(owner).or_default().add_cell(cell);
            }
            if *model != 0 {
                models.entry(*model).or_default().add_cell(cell);
            }
            let entry = sessions
                .entry(*session)
                .or_insert_with(|| (owner, Sum::default(), Vec::new()));
            entry.1.add_cell(cell);
            entry.2.extend(
                (0..SLOT_MINUTES)
                    .filter(|bit| cell.minutes & (1 << bit) != 0)
                    .map(|bit| u64::from(*slot) * SLOT_MINUTES + bit),
            );
        }

        // 每一分钟有几个会话在手上。
        let (first_minute, end_minute) = (from_slot * SLOT_MINUTES, to_slot * SLOT_MINUTES);
        let mut busy = vec![0u16; (end_minute - first_minute).min(60 * 24 * 366 * 20) as usize];
        let mut projects: HashMap<String, Project> = HashMap::new();
        let mut listed = Vec::new();
        for (session, (owner, sum, minutes)) in &mut sessions {
            minutes.sort_unstable();
            minutes.dedup();
            let spans = in_hand(minutes, end_minute);
            for (from, to) in &spans {
                for minute in *from..*to {
                    if let Some(count) = busy.get_mut((minute - first_minute) as usize) {
                        *count = count.saturating_add(1);
                    }
                }
            }
            sum.minutes = spans.iter().map(|(from, to)| to - from).sum();
            sum.sessions = 1;
            total.minutes += sum.minutes;
            total.sessions += 1;
            let slot = owners.entry(*owner).or_default();
            slot.minutes += sum.minutes;
            slot.sessions += 1;
            let known = self.sessions.get(*session as usize);
            let (name, path) = project_of(known.map_or("", |session| session.cwd.as_str()));
            let project = projects.entry(path.clone()).or_insert_with(|| Project {
                name: name.clone(),
                path,
                sum: Sum::default(),
            });
            project.sum.tokens.add(sum.tokens);
            project.sum.replies += sum.replies;
            project.sum.prompts += sum.prompts;
            project.sum.minutes += sum.minutes;
            project.sum.sessions += 1;
            listed.push((
                name,
                known.map(|session| session.branch.clone()).unwrap_or_default(),
                *owner,
                minutes.first().copied().unwrap_or(first_minute) * 60,
                minutes.last().copied().unwrap_or(first_minute) * 60,
                *sum,
            ));
        }

        let mut report = Report {
            total,
            ..Report::default()
        };
        let mut bar_active = vec![0u64; bar_count];
        for (index, count) in busy.iter().enumerate() {
            if *count == 0 {
                continue;
            }
            let at_s = (first_minute + index as u64) * 60;
            report.active += 1;
            report.parallel += u64::from(*count >= 2);
            report.peak = report.peak.max(u64::from(*count));
            report.depth[usize::from(*count).min(4) - 1] += 1;
            let local = at_s as i64 + range.zone_s;
            let weekday = (local.div_euclid(86_400) + 3).rem_euclid(7) as usize;
            let hour = (local.rem_euclid(86_400) / 3600) as usize;
            report.heat[weekday][hour] += 1;
            if let Some(active) = bar_active.get_mut((bar_of(at_s) - first_bar) as usize) {
                *active += 1;
            }
        }

        // 各家：profile 都列，别的有数才列。
        let mut order: Vec<Owner> = owners
            .iter()
            .filter(|(owner, sum)| matches!(owner, Owner::Profile(_)) || **sum != Sum::default())
            .map(|(owner, _)| *owner)
            .collect();
        order.sort();
        report.owners = order
            .iter()
            .map(|owner| (*owner, owners.get(owner).copied().unwrap_or_default()))
            .collect();
        report.bars = bars
            .iter()
            .zip(&bar_active)
            .enumerate()
            .map(|(index, (by, active))| Bar {
                local_s: (first_bar + index as i64) * bar_s + anchor,
                by_owner: order
                    .iter()
                    .map(|owner| by.get(owner).copied().unwrap_or_default())
                    .collect(),
                active: *active,
            })
            .collect();
        report.models = models
            .into_iter()
            .filter_map(|(model, sum)| Some((self.models.get(usize::from(model))?.clone(), sum)))
            .collect();
        report
            .models
            .sort_by(|a, b| (b.1.tokens.output, &a.0).cmp(&(a.1.tokens.output, &b.0)));
        report.projects = projects.into_values().collect();
        report
            .projects
            .sort_by(|a, b| (b.sum.tokens.output, &a.path).cmp(&(a.sum.tokens.output, &b.path)));
        listed.sort_by(|a, b| (b.4, &a.0).cmp(&(a.4, &b.0)));
        report.sessions = listed
            .into_iter()
            .take(SESSION_LIMIT)
            .map(|(project, branch, owner, first_s, last_s, sum)| SessionSum {
                project,
                branch,
                owner: order.iter().position(|known| *known == owner).unwrap_or(0),
                first_s,
                last_s,
                sum,
            })
            .collect();
        report
    }
}

/// 一个数据目录里登过哪些账号，和每个账号名下桌面版记着的那些 Code 会话（命令行会话的记号）。
///
/// 桌面版把每个会话写成 `claude-code-sessions/<账号>/<组织>/local_….json`，里面的 `cliSessionId`
/// 就是会话记录的文件名。账号写成 `<账号>/<组织>`；登过但还没开过会话的账号也在，只是名下是空的。
pub fn accounts_of(data_dir: &Path) -> Vec<(String, Vec<String>)> {
    let dirs = |dir: &Path| -> Vec<(String, std::path::PathBuf)> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut found: Vec<_> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .filter_map(|path| Some((path.file_name()?.to_str()?.to_owned(), path)))
            .collect();
        found.sort();
        found
    };
    let mut accounts = Vec::new();
    for (account, dir) in dirs(&data_dir.join("claude-code-sessions")) {
        for (org, dir) in dirs(&dir) {
            let mut sessions = Vec::new();
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.extension().is_none_or(|ext| ext != "json") {
                    continue;
                }
                let Ok(body) = std::fs::read(&path) else {
                    continue;
                };
                let [id] = pick(&body, ["cliSessionId"]);
                sessions.extend(id.and_then(text));
            }
            accounts.push((format!("{account}/{org}"), sessions));
        }
    }
    accounts
}

/// 哪些会话是哪个 profile 的。
///
/// 一个 profile 自己数据目录里的会话是它的。同一个账号在这台机器上别的 Claude 数据目录（`others`：
/// 没用 profile 开的那个 Claude、别的启动器的）里开的会话也算它的：统计是按账号分的，
/// 同一个账号不该因为从哪开的而分成两家。两个 profile 登的是同一个账号的话，算给排在前面的。
pub fn bind(profiles: &[std::path::PathBuf], others: &[std::path::PathBuf]) -> Binding {
    let mut binding = Binding {
        profiles: profiles.len(),
        ..Binding::default()
    };
    let mut owner_of: HashMap<String, usize> = HashMap::new();
    for (profile, folder) in profiles.iter().enumerate() {
        for (account, sessions) in accounts_of(folder) {
            owner_of.entry(account).or_insert(profile);
            for session in sessions {
                binding.by_session.entry(session).or_insert(profile);
            }
        }
    }
    for folder in others.iter().filter(|folder| !profiles.contains(folder)) {
        for (account, sessions) in accounts_of(folder) {
            let Some(profile) = owner_of.get(&account) else {
                continue;
            };
            for session in sessions {
                binding.by_session.entry(session).or_insert(*profile);
            }
        }
    }
    binding
}

// ───────────────────────── 额度的历史 ─────────────────────────

/// 额度的一个采样：什么时候（毫秒）、五小时的和每周的各用了百分之几。
pub type Level = (u64, Option<u8>, Option<u8>);

fn level_of(line: &str) -> Option<Level> {
    let mut parts = line.split(' ');
    let at = parts.next()?.parse().ok()?;
    let percent = |part: Option<&str>| part.and_then(|text| text.parse().ok());
    Some((at, percent(parts.next()), percent(parts.next())))
}

/// 把现在的额度记一笔。和上一笔一样（Claude 还没更新过）就不记。
pub fn note_level(path: &Path, level: Level) -> io::Result<()> {
    let known = std::fs::read_to_string(path).unwrap_or_default();
    if known.lines().next_back().and_then(level_of) == Some(level) {
        return Ok(());
    }
    let show = |percent: Option<u8>| percent.map_or_else(|| "-".to_owned(), |p| p.to_string());
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(file, "{} {} {}", level.0, show(level.1), show(level.2))
}

/// 一段时间里记下的额度，早的在前。
pub fn levels(path: &Path, from_ms: u64, to_ms: u64) -> Vec<Level> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(level_of)
        .filter(|level| (from_ms..to_ms).contains(&level.0))
        .collect()
}

// ───────────────────────── 看哪一段 ─────────────────────────

/// 人选的那几档。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Period {
    Today,
    #[default]
    Week,
    Month,
    All,
}

impl Period {
    pub const ALL: [Period; 4] = [Period::Today, Period::Week, Period::Month, Period::All];

    pub fn title(self) -> &'static str {
        match self {
            Period::Today => "Today",
            Period::Week => "7 days",
            Period::Month => "30 days",
            Period::All => "All time",
        }
    }
}

/// 一档对应哪一段：都照本地的钟面，到今天半夜为止。`span` 是账里最早和最晚的时刻。
pub fn range(period: Period, now_s: u64, zone_s: i64, span: Option<(u64, u64)>) -> Range {
    const DAY: i64 = 86_400;
    // 今天零点和明天零点，换回 UTC 的秒。
    let today = (now_s as i64 + zone_s).div_euclid(DAY) * DAY - zone_s;
    let end = today + DAY;
    let back = |days: i64| (end - days * DAY).max(0) as u64;
    let (from_s, bar_s) = match period {
        Period::Today => (back(1), 3600),
        Period::Week => (back(7), DAY as u64),
        Period::Month => (back(30), DAY as u64),
        Period::All => {
            let first = span.map_or(today, |(first, _)| {
                (first as i64 + zone_s).div_euclid(DAY) * DAY - zone_s
            });
            let days = ((end - first) / DAY).max(1);
            // 日子多了就一周一根，不然柱子细得看不清。
            (back(days), if days > 45 { 7 * DAY as u64 } else { DAY as u64 })
        }
    };
    Range {
        from_s,
        to_s: end.max(0) as u64,
        zone_s,
        bar_s,
    }
}

// ───────────────────────── 写给人看 ─────────────────────────

pub const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// 从 1970-01-01 起的第几天是几月几号。
fn month_day(days: i64) -> (usize, i64) {
    // 把一年当成从三月开始，闰日就落在年尾。
    let shifted = days + 719_468;
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    (((shifted_month + 2) % 12) as usize, day)
}

/// 本地钟面上的一个时刻是哪天：`Dec 5`。
pub fn day_text(local_s: i64) -> String {
    let (month, day) = month_day(local_s.div_euclid(86_400));
    format!("{} {day}", MONTHS[month])
}

/// 是星期几，周一是 0。
pub fn weekday(local_s: i64) -> usize {
    (local_s.div_euclid(86_400) + 3).rem_euclid(7) as usize
}

/// 是几点几分：`16:55`。
pub fn clock_text(local_s: i64) -> String {
    let of_day = local_s.rem_euclid(86_400);
    format!("{:02}:{:02}", of_day / 3600, of_day % 3600 / 60)
}

/// 一个数带上千位的逗号：`1,978`。
pub fn grouped(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// 一个数连同它数的东西：`1 project`、`3 projects`、`1,978 replies`。只有正好一个的时候用单数。
pub fn counted(count: u64, one: &str, many: &str) -> String {
    format!("{} {}", grouped(count), if count == 1 { one } else { many })
}

/// 一个大数写短：`925`、`4.8K`、`32.4M`、`8.35B`。
pub fn compact(count: u64) -> String {
    let scaled = |unit: u64, letter: &str| {
        let value = count as f64 / unit as f64;
        if value >= 100.0 {
            format!("{value:.0}{letter}")
        } else if value >= 10.0 {
            format!("{value:.1}{letter}")
        } else {
            format!("{value:.2}{letter}")
        }
    };
    match count {
        0..=999 => count.to_string(),
        1_000..=999_999 => scaled(1_000, "K"),
        1_000_000..=999_999_999 => scaled(1_000_000, "M"),
        _ => scaled(1_000_000_000, "B"),
    }
}

/// 一段时长写短：`0 min`、`42 min`、`7.1 h`、`55 h`。
pub fn span(minutes: u64) -> String {
    match minutes {
        0..=59 => format!("{minutes} min"),
        60..=5999 => format!("{:.1} h", minutes as f64 / 60.0),
        _ => format!("{} h", minutes / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exactly_one_is_singular() {
        assert_eq!(counted(0, "project", "projects"), "0 projects");
        assert_eq!(counted(1, "project", "projects"), "1 project");
        assert_eq!(counted(2, "reply", "replies"), "2 replies");
        assert_eq!(counted(1978, "prompt", "prompts"), "1,978 prompts");
    }
    use crate::testdir::TestDir;

    fn reply(session: &str, id: &str, stamp: &str, output: u64) -> String {
        format!(
            r#"{{"parentUuid":"p","isSidechain":false,"message":{{"model":"claude-fable-5-2","id":"{id}","type":"message","content":[{{"type":"text","text":"a \"usage\":{{}} inside words"}}],"usage":{{"input_tokens":4,"cache_creation_input_tokens":100,"cache_read_input_tokens":1000,"output_tokens":{output},"iterations":[{{"input_tokens":4}}]}}}},"type":"assistant","uuid":"u-{id}","timestamp":"{stamp}","cwd":"/Users/me/code/app/.claude/worktrees/fix-1","sessionId":"{session}","gitBranch":"fix/one","entrypoint":"claude-desktop"}}"#
        ) + "\n"
    }

    fn prompt(session: &str, uuid: &str, stamp: &str) -> String {
        format!(
            r#"{{"type":"user","message":{{"role":"user","content":"hello"}},"uuid":"{uuid}","timestamp":"{stamp}","sessionId":"{session}","cwd":"/Users/me/code/app"}}"#
        ) + "\n"
    }

    fn account(session: &str, key: &str) -> String {
        format!(
            r#"{{"type":"api-request","sessionId":"{session}","id":"r","timestamp":"2026-12-01T00:00:00.000Z","params":{{"deep":[1,{{"x":"}}"}}]}},"account":"{key}"}}"#
        ) + "\n"
    }

    fn day(range_from: &str, days: u64) -> Range {
        let from_s = crate::usage::iso_ms(range_from).expect("时刻写错了") / 1000;
        Range {
            from_s,
            to_s: from_s + days * 86_400,
            zone_s: 0,
            bar_s: 86_400,
        }
    }

    #[test]
    fn a_value_is_skipped_whatever_is_inside_it() {
        let object = br#"{"a":"x\"}]","b":{"c":[1,{"d":"]"}],"e":null},"f":12,"g":true}"#;
        let [a, b, f, g, missing] = pick(object, ["a", "b", "f", "g", "zz"]);
        assert_eq!(a, Some(&br#""x\"}]""#[..]));
        assert_eq!(b, Some(&br#"{"c":[1,{"d":"]"}],"e":null}"#[..]));
        assert_eq!(f.and_then(number), Some(12));
        assert_eq!(g, Some(&b"true"[..]));
        assert_eq!(missing, None);
        // 截断的一行不是一个对象。
        assert_eq!(walk(br#"{"a":"x"#, |_, _| true), None);
    }

    #[test]
    fn escapes_in_a_string_are_undone() {
        assert_eq!(text(br#""plain""#).as_deref(), Some("plain"));
        let escaped = [&b"\"a\\/b\\\\c\\n\\"[..], b"u4e2d\""].concat();
        assert_eq!(text(&escaped).as_deref(), Some("a/b\\c\n\u{4e2d}"));
        assert_eq!(text(b"12"), None);
    }

    #[test]
    fn a_reply_gives_its_model_and_tokens() {
        let line = reply("s1", "msg_1", "2026-12-01T10:07:30.000Z", 925);
        let (origin, event) = read_line(line.as_bytes()).expect("这一行读不出来");
        assert_eq!(origin.session, "s1");
        assert_eq!(origin.branch, "fix/one");
        assert_eq!(origin.entry, "claude-desktop");
        let Event::Reply { model, tokens, .. } = event else {
            panic!("不是一条回答");
        };
        assert_eq!(model, "claude-fable-5-2");
        assert_eq!(
            tokens,
            Tokens {
                input: 4,
                output: 925,
                cache_write: 100,
                cache_read: 1000
            }
        );
        assert_eq!(tokens.cache_hit(), Some(90));
    }

    #[test]
    fn only_what_a_person_said_counts_as_a_prompt() {
        let said = prompt("s1", "u1", "2026-12-01T10:00:00.000Z");
        assert!(matches!(
            read_line(said.as_bytes()),
            Some((_, Event::Prompt { .. }))
        ));
        let lines = [
            // 工具的回话。
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"ok"}]},"toolUseResult":{"usage":{"output_tokens":5}},"uuid":"u2","timestamp":"2026-12-01T10:00:00.000Z","sessionId":"s1"}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"ok"}]},"uuid":"u3","timestamp":"2026-12-01T10:00:00.000Z","sessionId":"s1"}"#,
            // 程序自己塞进去的。
            r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"note"},"uuid":"u4","timestamp":"2026-12-01T10:00:00.000Z","sessionId":"s1"}"#,
            r#"{"type":"user","message":{"role":"user","content":"<task-notification>done"},"uuid":"u5","timestamp":"2026-12-01T10:00:00.000Z","sessionId":"s1"}"#,
            // 子代理收到的任务。
            r#"{"type":"user","isSidechain":true,"message":{"role":"user","content":"do it"},"uuid":"u6","timestamp":"2026-12-01T10:00:00.000Z","sessionId":"s1"}"#,
            // 别的类型。
            r#"{"type":"file-history-snapshot","sessionId":"s1","snapshot":{"big":[1,2,3]}}"#,
        ];
        for line in lines {
            assert_eq!(read_line(line.as_bytes()), None, "{line}");
        }
        // 带图的一句话也是人说的。
        let picture = r#"{"type":"user","message":{"role":"user","content":[{"type":"image","source":{}},{"type":"text","text":"see"}]},"uuid":"u7","timestamp":"2026-12-01T10:00:00.000Z","sessionId":"s1"}"#;
        assert!(read_line(picture.as_bytes()).is_some());
    }

    #[test]
    fn a_file_is_read_once_and_then_only_what_was_added() {
        let dir = TestDir::new("stats-scan");
        let project = dir.path().join("proj");
        std::fs::create_dir_all(project.join("s1/subagents")).expect("建不了目录");
        let file = project.join("s1.jsonl");
        let first = prompt("s1", "u1", "2026-12-01T10:00:00.000Z")
            + &reply("s1", "m1", "2026-12-01T10:01:00.000Z", 10)
            // 同一条回答的第二块：同一个记号，不能再记一遍。
            + &reply("s1", "m1", "2026-12-01T10:01:01.000Z", 10);
        // 最后半行还没写完。
        std::fs::write(&file, format!("{first}{{\"type\":\"assis")).expect("写不了");
        std::fs::write(
            project.join("s1/subagents/agent-a.jsonl"),
            reply("s1", "m9", "2026-12-01T10:02:00.000Z", 7),
        )
        .expect("写不了");

        let mut index = Index::default();
        let scan = index.scan(dir.path(), u64::MAX);
        assert!(scan.changed);
        assert_eq!(scan.left, 0);
        let all = index.report(day("2026-12-01T00:00:00Z", 1), &Binding::default(), None);
        assert_eq!((all.total.replies, all.total.prompts), (2, 1));
        assert_eq!(all.total.tokens.output, 17);
        assert_eq!(all.total.sessions, 1);

        // 没变：什么都不读。
        assert_eq!(index.scan(dir.path(), u64::MAX), Scan::default());

        // 那半行写完了，又多了一条；另一个文件抄了一条老的。
        std::fs::write(
            &file,
            first.clone() + &reply("s1", "m2", "2026-12-01T10:20:00.000Z", 5),
        )
        .expect("写不了");
        std::fs::write(
            project.join("s2.jsonl"),
            reply("s2", "m1", "2026-12-01T10:01:00.000Z", 10)
                + &reply("s2", "m3", "2026-12-01T11:00:00.000Z", 1),
        )
        .expect("写不了");
        assert!(index.scan(dir.path(), u64::MAX).changed);
        let all = index.report(day("2026-12-01T00:00:00Z", 1), &Binding::default(), None);
        assert_eq!(all.total.replies, 4);
        assert_eq!(all.total.tokens.output, 23);
        assert_eq!(all.total.sessions, 2);

        // 存下来再读回来，一模一样；接着读也没有新东西。
        let saved = dir.path().join("index");
        index.save(&saved).expect("存不了");
        let mut again = Index::load(&saved);
        assert_eq!(again, index);
        assert_eq!(again.scan(dir.path(), u64::MAX), Scan::default());
        // 读不懂的账本当成空的。
        std::fs::write(&saved, "something else\n").expect("写不了");
        assert_eq!(Index::load(&saved), Index::default());
    }

    #[test]
    fn a_scan_stops_at_its_budget_and_says_what_is_left() {
        let dir = TestDir::new("stats-budget");
        for name in ["a", "b", "c"] {
            std::fs::write(
                dir.path().join(format!("{name}.jsonl")),
                reply(name, name, "2026-12-01T10:00:00.000Z", 1),
            )
            .expect("写不了");
        }
        let mut index = Index::default();
        let first = index.scan(dir.path(), 1);
        assert!(first.read > 0 && first.left > 0);
        let mut rounds = 1;
        while index.scan(dir.path(), 1).left > 0 {
            rounds += 1;
        }
        assert_eq!(rounds, 2);
        let all = index.report(day("2026-12-01T00:00:00Z", 1), &Binding::default(), None);
        assert_eq!(all.total.replies, 3);
    }

    #[test]
    fn usage_goes_to_the_profile_that_owns_the_session_or_the_account() {
        let dir = TestDir::new("stats-owner");
        let write = |name: &str, body: String| {
            std::fs::write(dir.path().join(format!("{name}.jsonl")), body).expect("写不了");
        };
        // s1 是 profile 0 的，用的账号是 K1；s2 没登记在哪个 profile 里，但也是 K1。
        write(
            "s1",
            account("s1", "K1") + &reply("s1", "m1", "2026-12-01T10:00:00.000Z", 10),
        );
        write(
            "s2",
            account("s2", "K1") + &reply("s2", "m2", "2026-12-01T10:00:00.000Z", 20),
        );
        // s3 是另一个账号；s4 看不出来。
        write(
            "s3",
            account("s3", "K2") + &reply("s3", "m3", "2026-12-01T10:00:00.000Z", 40),
        );
        write("s4", reply("s4", "m4", "2026-12-01T10:00:00.000Z", 80));
        let mut index = Index::default();
        index.scan(dir.path(), u64::MAX);
        let binding = Binding {
            profiles: 2,
            by_session: HashMap::from([("s1".to_owned(), 0)]),
        };
        let report = index.report(day("2026-12-01T00:00:00Z", 1), &binding, None);
        let output: Vec<_> = report
            .owners
            .iter()
            .map(|(owner, sum)| (*owner, sum.tokens.output))
            .collect();
        assert_eq!(
            output,
            [
                (Owner::Profile(0), 30),
                // 没用过的 profile 也列着。
                (Owner::Profile(1), 0),
                (Owner::Account(1), 40),
                (Owner::Unknown, 80),
            ]
        );
        assert_eq!(report.bars.len(), 1);
        assert_eq!(report.bars[0].by_owner[0].tokens.output, 30);
        // 只看一家：合计、列表、柱子里都只有它。
        let other = index.report(day("2026-12-01T00:00:00Z", 1), &binding, Some(Owner::Account(1)));
        assert_eq!(other.total.tokens.output, 40);
        assert_eq!(other.total.sessions, 1);
        assert_eq!(other.owners.len(), 1);
        assert_eq!(other.bars[0].by_owner.len(), 1);
        let idle = index.report(day("2026-12-01T00:00:00Z", 1), &binding, Some(Owner::Profile(1)));
        assert_eq!(idle.total, Sum::default());
        assert_eq!(idle.owners, [(Owner::Profile(1), Sum::default())]);
        assert_eq!(report.models[0].1.tokens.output, 150);
        assert_eq!(report.projects[0].name, "app");
        assert_eq!(report.projects[0].path, "/Users/me/code/app");
        assert_eq!(report.projects[0].sum.sessions, 4);
    }

    #[test]
    fn time_in_hand_is_the_union_and_overlap_is_parallel() {
        let dir = TestDir::new("stats-hand");
        // s1：10:00 和 10:05 各一条，在手 10:00–10:15。s2：10:12 一条，在手 10:12–10:22。
        std::fs::write(
            dir.path().join("s1.jsonl"),
            reply("s1", "a", "2026-12-01T10:00:10.000Z", 1)
                + &reply("s1", "b", "2026-12-01T10:05:00.000Z", 1),
        )
        .expect("写不了");
        std::fs::write(
            dir.path().join("s2.jsonl"),
            reply("s2", "c", "2026-12-01T10:12:00.000Z", 1),
        )
        .expect("写不了");
        let mut index = Index::default();
        index.scan(dir.path(), u64::MAX);
        let report = index.report(day("2026-12-01T00:00:00Z", 1), &Binding::default(), None);
        assert_eq!(report.active, 22);
        assert_eq!(report.parallel, 3);
        assert_eq!(report.peak, 2);
        assert_eq!(report.depth, [19, 3, 0, 0]);
        assert_eq!(report.total.minutes, 25);
        // 2026-12-01 是周二。
        assert_eq!(report.heat[1][10], 22);
        assert_eq!(report.bars[0].active, 22);
        // 换一个时区，落在另一个钟点上。
        let east = Range {
            zone_s: 8 * 3600,
            ..day("2026-12-01T00:00:00Z", 1)
        };
        assert_eq!(index.report(east, &Binding::default(), None).heat[1][18], 22);
        assert_eq!(
            index.span(),
            Some((1_796_119_200, 1_796_119_200 + SLOT_SECS))
        );
    }

    #[test]
    fn bars_follow_the_local_clock() {
        let dir = TestDir::new("stats-bars");
        std::fs::write(
            dir.path().join("s1.jsonl"),
            // UTC 的 11-30 23:30，在东八区已经是 12-01 的早上。
            reply("s1", "a", "2026-11-30T23:30:00.000Z", 1),
        )
        .expect("写不了");
        let mut index = Index::default();
        index.scan(dir.path(), u64::MAX);
        let from_s = crate::usage::iso_ms("2026-11-29T16:00:00Z").expect("时刻写错了") / 1000;
        let range = Range {
            from_s,
            to_s: from_s + 3 * 86_400,
            zone_s: 8 * 3600,
            bar_s: 86_400,
        };
        let report = index.report(range, &Binding::default(), None);
        let output: Vec<_> = report
            .bars
            .iter()
            .map(|bar| bar.by_owner.iter().map(|sum| sum.tokens.output).sum::<u64>())
            .collect();
        assert_eq!(output, [0, 1, 0]);
        // 一周一根：从周一开始。2026-11-30 是周一。
        let weekly = Range {
            bar_s: 7 * 86_400,
            ..range
        };
        let bars = index.report(weekly, &Binding::default(), None).bars;
        // 这三天（周一到周三）在同一周里。
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].local_s.rem_euclid(7 * 86_400), 4 * 86_400);
    }

    #[test]
    fn the_desktop_session_files_name_their_transcripts() {
        let dir = TestDir::new("stats-bound");
        let inner = dir.path().join("claude-code-sessions/acct/org");
        std::fs::create_dir_all(&inner).expect("建不了目录");
        std::fs::write(
            inner.join("local_1.json"),
            r#"{"sessionId":"local_1","nested":{"cliSessionId":"wrong"},"cliSessionId":"abc-1"}"#,
        )
        .expect("写不了");
        std::fs::write(inner.join("scheduled-tasks.json"), r#"{"scheduledTasks":[]}"#)
            .expect("写不了");
        assert_eq!(
            accounts_of(dir.path()),
            [("acct/org".to_owned(), vec!["abc-1".to_owned()])]
        );
        assert!(accounts_of(&dir.path().join("nowhere")).is_empty());
    }

    #[test]
    fn the_same_account_elsewhere_on_this_mac_counts_for_the_profile() {
        let dir = TestDir::new("stats-account");
        let session = |folder: &str, account: &str, id: &str| {
            let inner = dir.path().join(folder).join("claude-code-sessions").join(account);
            std::fs::create_dir_all(&inner).expect("建不了目录");
            if !id.is_empty() {
                std::fs::write(
                    inner.join(format!("local_{id}.json")),
                    format!(r#"{{"cliSessionId":"{id}"}}"#),
                )
                .expect("写不了");
            }
        };
        // 第一个 profile 登了账号 a，自己还没开过会话；第二个登了 b，开过一个。
        session("one", "a/org", "");
        session("two", "b/org", "s-two");
        // 别处：同一个 a 开过两个，同一个 b 开过一个，还有一个谁都没登的 c。
        session("else", "a/org", "s-a1");
        session("else", "a/org", "s-a2");
        session("else", "b/org", "s-b1");
        session("else", "c/org", "s-c1");
        // 账号一样、组织不一样：不是同一家。
        session("else", "a/other", "s-x");
        let at = |name: &str| dir.path().join(name);
        let binding = bind(&[at("one"), at("two")], &[at("else"), at("two"), at("nowhere")]);
        assert_eq!(binding.profiles, 2);
        let mut bound: Vec<(&str, usize)> = binding
            .by_session
            .iter()
            .map(|(session, profile)| (session.as_str(), *profile))
            .collect();
        bound.sort();
        assert_eq!(bound, [("s-a1", 0), ("s-a2", 0), ("s-b1", 1), ("s-two", 1)]);
    }

    #[test]
    fn a_level_is_noted_only_when_it_changed() {
        let dir = TestDir::new("stats-levels");
        let path = dir.path().join("limits");
        for level in [
            (1000, Some(10), None),
            (1000, Some(10), None),
            (2000, Some(12), Some(40)),
        ] {
            note_level(&path, level).expect("记不了");
        }
        assert_eq!(
            levels(&path, 0, 5000),
            [(1000, Some(10), None), (2000, Some(12), Some(40))]
        );
        assert_eq!(levels(&path, 1500, 5000).len(), 1);
    }

    #[test]
    fn a_period_ends_at_local_midnight() {
        // 2026-12-06 13:00 UTC，东八区是 21:00。
        let now = crate::usage::iso_ms("2026-12-06T13:00:00Z").expect("时刻写错了") / 1000;
        let zone = 8 * 3600;
        let midnight = crate::usage::iso_ms("2026-12-06T16:00:00Z").expect("时刻写错了") / 1000;
        let today = range(Period::Today, now, zone, None);
        assert_eq!((today.to_s, today.to_s - today.from_s, today.bar_s), (midnight, 86_400, 3600));
        let week = range(Period::Week, now, zone, None);
        assert_eq!((week.to_s - week.from_s, week.bar_s), (7 * 86_400, 86_400));
        // 账里最早的是 10 天前：一天一根。100 天前：一周一根。
        let all = range(Period::All, now, zone, Some((now - 10 * 86_400, now)));
        assert_eq!(((all.to_s - all.from_s) / 86_400, all.bar_s), (11, 86_400));
        let long = range(Period::All, now, zone, Some((now - 100 * 86_400, now)));
        assert_eq!(long.bar_s, 7 * 86_400);
        // 空账：就看今天。
        assert_eq!(range(Period::All, now, zone, None).from_s, today.from_s);
    }

    #[test]
    fn dates_are_written_the_short_way() {
        let local = crate::usage::iso_ms("2026-12-05T16:55:00Z").expect("时刻写错了") as i64 / 1000;
        assert_eq!(day_text(local), "Dec 5");
        assert_eq!(clock_text(local), "16:55");
        // 2026-12-05 是周六。
        assert_eq!(WEEKDAYS[weekday(local)], "Sat");
        assert_eq!(day_text(0), "Jan 1");
        let leap = crate::usage::iso_ms("2028-02-29T00:00:00Z").expect("时刻写错了") as i64 / 1000;
        assert_eq!(day_text(leap), "Feb 29");
        assert_eq!(grouped(1978), "1,978");
        assert_eq!(grouped(12), "12");
        assert_eq!(grouped(1_000_000), "1,000,000");
    }

    #[test]
    fn numbers_are_written_short() {
        let shown: Vec<_> = [0, 925, 4_800, 34_812, 2_630_000, 32_380_000, 8_350_000_000]
            .into_iter()
            .map(compact)
            .collect();
        assert_eq!(shown, ["0", "925", "4.80K", "34.8K", "2.63M", "32.4M", "8.35B"]);
        assert_eq!(span(42), "42 min");
        assert_eq!(span(426), "7.1 h");
        assert_eq!(span(6000), "100 h");
    }
}
