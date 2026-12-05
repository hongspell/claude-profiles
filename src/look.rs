//! 一个 profile 的外观设置：颜色、边框、名字标签、菜单栏项。纯计算加一个小文件的读写。
//!
//! 存在 `<root>/profiles/<名字>/look`，每行 `键=值`。文件没有、缺项、有读不懂的项都不算错：
//! 缺的和读不懂的用默认值，界面不能因为一个设置文件就起不来。

use std::fmt;
use std::io;
use std::path::PathBuf;

use crate::profile::Profile;
use crate::tools;

const FILE: &str = "look";

pub const MIN_WIDTH: u8 = 1;
pub const MAX_WIDTH: u8 = 10;
const DEFAULT_WIDTH: u8 = 3;

/// 一个颜色（sRGB）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// 新建 profile 时轮着用的颜色。挑的是深色、浅色窗口上都看得清，彼此又分得开的几个。
pub const PALETTE: [(&str, Color); 8] = [
    ("coral", Color::rgb(0xd9, 0x77, 0x57)),
    ("indigo", Color::rgb(0x6c, 0x78, 0xe0)),
    ("teal", Color::rgb(0x3f, 0x9e, 0x9a)),
    ("amber", Color::rgb(0xd9, 0xa4, 0x41)),
    ("purple", Color::rgb(0xa8, 0x73, 0xd1)),
    ("rose", Color::rgb(0xd8, 0x64, 0x8a)),
    ("sky", Color::rgb(0x4e, 0x94, 0xd8)),
    ("green", Color::rgb(0x6f, 0xa3, 0x7a)),
];

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// `#rrggbb`、`rrggbb`，或者调色板里的名字。
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Some((_, color)) = PALETTE
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(text))
        {
            return Some(*color);
        }
        let hex = text.strip_prefix('#').unwrap_or(text);
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let part = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).ok();
        Some(Self::rgb(part(0)?, part(2)?, part(4)?))
    }

    /// 调色板里叫什么；不在调色板里就没有名字。
    pub fn name(self) -> Option<&'static str> {
        PALETTE
            .iter()
            .find(|(_, color)| *color == self)
            .map(|(name, _)| *name)
    }

    /// 压在这个颜色上的字用深色还是浅色看得清。按人眼对三原色的敏感程度加权算亮度。
    // 只有界面程序（`claude-profiles-ui`）用到。
    #[allow(dead_code)]
    pub fn is_light(self) -> bool {
        let luma =
            0.299 * f64::from(self.r) + 0.587 * f64::from(self.g) + 0.114 * f64::from(self.b);
        luma > 160.0
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

/// 一个 profile 的外观设置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    pub color: Color,
    /// 给它的每个窗口画一圈边框。
    pub border: bool,
    /// 边框的粗细，单位是点。
    pub width: u8,
    /// 在边框上沿挂一个写着名字的小标签。
    pub label: bool,
    /// 在菜单栏放一个带颜色的字。
    pub menu: bool,
}

impl Look {
    pub const fn with_color(color: Color) -> Self {
        Self {
            color,
            border: true,
            width: DEFAULT_WIDTH,
            label: true,
            menu: true,
        }
    }

    /// 有没有任何要画的东西。一样都不要的话，界面进程根本不用起。
    pub fn wants_anything(&self) -> bool {
        self.border || self.label || self.menu
    }

    /// 改一项。键或值不认识时说明能填什么。
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        let switch = |value: &str| match value {
            "on" | "开" => Ok(true),
            "off" | "关" => Ok(false),
            _ => Err(format!("{key} 只能是 on 或 off，不是 {value:?}")),
        };
        match key {
            "color" => {
                self.color = Color::parse(value).ok_or_else(|| {
                    let names: Vec<&str> = PALETTE.iter().map(|(name, _)| *name).collect();
                    format!(
                        "颜色 {value:?} 看不懂：写成 #rrggbb，或者用这几个名字之一：{}",
                        names.join("、")
                    )
                })?;
            }
            "border" => self.border = switch(value)?,
            "label" => self.label = switch(value)?,
            "menu" => self.menu = switch(value)?,
            "width" => {
                self.width = value
                    .parse::<u8>()
                    .ok()
                    .filter(|width| (MIN_WIDTH..=MAX_WIDTH).contains(width))
                    .ok_or_else(|| {
                        format!("边框粗细要在 {MIN_WIDTH} 到 {MAX_WIDTH} 之间，不是 {value:?}")
                    })?;
            }
            _ => {
                return Err(format!(
                    "没有 {key:?} 这一项。能改的有：color、border、width、label、menu"
                ));
            }
        }
        Ok(())
    }

    fn to_text(self) -> String {
        let switch = |on: bool| if on { "on" } else { "off" };
        format!(
            "color={}\nborder={}\nwidth={}\nlabel={}\nmenu={}\n",
            self.color,
            switch(self.border),
            self.width,
            switch(self.label),
            switch(self.menu)
        )
    }

    /// 从文件内容读。读不懂的行跳过，没写到的项保持 `self` 原来的值。
    fn overlaid_with(mut self, text: &str) -> Self {
        for line in text.lines() {
            if let Some((key, value)) = line.split_once('=') {
                let _ = self.set(key.trim(), value.trim());
            }
        }
        self
    }
}

impl fmt::Display for Look {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let switch = |on: bool| if on { "开" } else { "关" };
        write!(f, "颜色 {}", self.color)?;
        if let Some(name) = self.color.name() {
            write!(f, "（{name}）")?;
        }
        write!(
            f,
            "；边框 {}，粗 {}；名字标签 {}；菜单栏项 {}",
            switch(self.border),
            self.width,
            switch(self.label),
            switch(self.menu)
        )
    }
}

fn path(profile: &Profile) -> PathBuf {
    profile.dir().join(FILE)
}

/// 调色板里别人还没用的第一个颜色；都用过了就按“已有几个”轮着来。
pub fn pick_color(taken: &[Color]) -> Color {
    PALETTE
        .iter()
        .map(|(_, color)| *color)
        .find(|color| !taken.contains(color))
        .unwrap_or(PALETTE[taken.len() % PALETTE.len()].1)
}

/// 名字散列到调色板上。给没有设置文件、又没法写一个的时候用：同一个名字每次得到同一个颜色。
fn color_by_name(name: &str) -> Color {
    let sum = name
        .bytes()
        .fold(0usize, |sum, byte| sum.wrapping_mul(31) + usize::from(byte));
    PALETTE[sum % PALETTE.len()].1
}

/// 读一个 profile 的外观设置。没有文件时颜色按名字定，别的都是默认值。
pub fn load(profile: &Profile) -> Look {
    let base = Look::with_color(color_by_name(profile.name()));
    match std::fs::read_to_string(path(profile)) {
        Ok(text) => base.overlaid_with(&text),
        Err(_) => base,
    }
}

/// 这个 profile 有没有自己的设置文件。
pub fn exists(profile: &Profile) -> bool {
    tools::exists(&path(profile))
}

/// 存下来。先写到旁边再改名换上，读的人不会读到半截。
pub fn save(profile: &Profile, look: &Look) -> io::Result<()> {
    let target = path(profile);
    let staging = profile.dir().join(format!(".{FILE}.new"));
    std::fs::write(&staging, look.to_text())?;
    std::fs::rename(&staging, &target)
}

/// 设置文件上次改动的时刻。界面进程靠它发现“设置改了，要重读”。
// 只有界面程序（`claude-profiles-ui`）用到。
#[allow(dead_code)]
pub fn modified(profile: &Profile) -> Option<std::time::SystemTime> {
    std::fs::metadata(path(profile)).ok()?.modified().ok()
}

/// 菜单栏徽标里写的那个字符：名字里第一个英文字母或数字，字母写成大写。
/// 名字里一个都没有（比如全是中文）就什么都不写，徽标只是一个带颜色的圆点。
// 只有界面程序（`claude-profiles-ui`）用到。
#[allow(dead_code)]
pub fn letter(name: &str) -> String {
    name.chars()
        .find(char::is_ascii_alphanumeric)
        .map(|first| first.to_ascii_uppercase().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn colours_are_read_in_the_usual_spellings() {
        assert_eq!(Color::parse("#8993f5"), Some(Color::rgb(0x89, 0x93, 0xf5)));
        assert_eq!(Color::parse("2F8F88"), Some(Color::rgb(0x2f, 0x8f, 0x88)));
        assert_eq!(Color::parse(" teal "), Some(PALETTE[2].1));
        assert_eq!(Color::parse("Coral"), Some(PALETTE[0].1));
        for bad in ["", "#12345", "#1234567", "#12345g", "红", "#ｆｆｆｆｆｆ"] {
            assert_eq!(Color::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_colour_prints_the_way_it_is_read() {
        let color = Color::rgb(0x0a, 0xb0, 0xff);
        assert_eq!(color.to_string(), "#0ab0ff");
        assert_eq!(Color::parse(&color.to_string()), Some(color));
        assert_eq!(PALETTE[3].1.name(), Some("amber"));
        assert_eq!(color.name(), None);
    }

    #[test]
    fn text_on_a_colour_is_chosen_by_its_brightness() {
        assert!(Color::rgb(0xff, 0xff, 0xff).is_light());
        assert!(Color::rgb(0xf5, 0xd7, 0x6e).is_light());
        assert!(!Color::rgb(0, 0, 0).is_light());
        assert!(!Color::rgb(0x5b, 0x6e, 0xe1).is_light());
    }

    #[test]
    fn each_new_profile_gets_a_colour_nobody_has() {
        assert_eq!(pick_color(&[]), PALETTE[0].1);
        assert_eq!(pick_color(&[PALETTE[0].1, PALETTE[2].1]), PALETTE[1].1);
        // 不在调色板里的颜色不占位置。
        assert_eq!(pick_color(&[Color::rgb(1, 2, 3)]), PALETTE[0].1);
        // 都用过了：轮着来，不出错。
        let all: Vec<Color> = PALETTE.iter().map(|(_, color)| *color).collect();
        assert_eq!(pick_color(&all), PALETTE[0].1);
        let mut more = all.clone();
        more.push(PALETTE[0].1);
        assert_eq!(pick_color(&more), PALETTE[1].1);
    }

    #[test]
    fn settings_change_one_at_a_time_and_bad_ones_are_refused() {
        let mut look = Look::with_color(PALETTE[0].1);
        look.set("color", "#102030").expect("改颜色");
        look.set("border", "off").expect("关边框");
        look.set("width", "5").expect("改粗细");
        look.set("label", "关").expect("关标签");
        look.set("menu", "off").expect("关菜单栏项");
        assert_eq!(
            look,
            Look {
                color: Color::rgb(0x10, 0x20, 0x30),
                border: false,
                width: 5,
                label: false,
                menu: false
            }
        );
        assert!(!look.wants_anything());
        let before = look;
        for (key, value) in [
            ("color", "nope"),
            ("border", "yes"),
            ("width", "0"),
            ("width", "11"),
            ("width", "x"),
            ("shape", "round"),
        ] {
            assert!(look.set(key, value).is_err(), "{key}={value}");
            assert_eq!(look, before, "{key}={value} 不该改动任何东西");
        }
    }

    #[test]
    fn settings_survive_a_round_trip_through_the_file() {
        let dir = TestDir::new("look-file");
        let profile = Profile::new(dir.path(), "工作1").expect("名字合法");
        std::fs::create_dir_all(profile.dir()).expect("建目录");
        assert!(!exists(&profile));
        assert_eq!(modified(&profile), None);
        // 没有文件：同一个名字每次读到同一个颜色，别的是默认值。
        let fallback = load(&profile);
        assert_eq!(fallback, load(&profile));
        assert_eq!(fallback, Look::with_color(fallback.color));

        let mut look = Look::with_color(Color::rgb(0x89, 0x93, 0xf5));
        look.width = 6;
        look.label = false;
        save(&profile, &look).expect("存设置");
        assert!(exists(&profile));
        assert!(modified(&profile).is_some());
        assert_eq!(load(&profile), look);
        // 旁边没有留下临时文件。
        let names: Vec<String> = std::fs::read_dir(profile.dir())
            .expect("列目录")
            .map(|entry| {
                entry
                    .expect("目录项")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, ["look"]);
    }

    #[test]
    fn a_damaged_file_only_loses_the_damaged_lines() {
        let base = Look::with_color(PALETTE[1].1);
        let read =
            base.overlaid_with("color=#010203\nwidth=99\nnonsense\nlabel=off\n=x\nmenu=maybe\n");
        assert_eq!(
            read,
            Look {
                color: Color::rgb(1, 2, 3),
                label: false,
                ..base
            }
        );
    }

    #[test]
    fn the_menu_bar_letter_is_the_first_ascii_letter_or_digit() {
        assert_eq!(letter("work"), "W");
        assert_eq!(letter("工作1"), "1");
        assert_eq!(letter("ßeta"), "E");
        assert_eq!(letter("个人 side"), "S");
        assert_eq!(letter("试用"), "");
        assert_eq!(letter(""), "");
    }
}
