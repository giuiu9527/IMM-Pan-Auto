use crate::{db, drive::valid_name};
use anyhow::{Result, bail, ensure};
use imm_pan_native::*;
use regex::Regex;
use rusqlite::Connection;
use serde_json::{Value as V, json};
use unicode_normalization::UnicodeNormalization;

pub const DEFAULT: &str = "推荐打印\n首单免费\n次日达\n加微信\n加V\n公众号\n关注\n扫码\n广告\n免费领\n资料群\n客服\n淘宝\n拼多多\n谨防\n防走丢\n更多资源";
pub fn settings(c: &Connection) -> Result<V> {
    Ok(
        json!({"ad_keywords":db::setting(c,"ad_keywords",DEFAULT)?,"ad_whitelist":db::setting(c,"ad_whitelist","")?,
        "ad_action":db::setting(c,"ad_action","skip")?,"ad_action_text":db::setting(c,"ad_action_text","")?,"rules":db::rules(c)?}),
    )
}
fn strip(c: char) -> bool {
    !c.is_control()
        && !c.is_whitespace()
        && !matches!(c,'\u{200b}'..='\u{200f}'|'\u{2060}'|'\u{feff}'|'\u{ad}'|'\u{202a}'..='\u{202e}')
}
fn folded(s: &str, loose: bool) -> String {
    s.nfkc()
        .filter(|c| strip(*c))
        .map(|c| if loose && "I1|ǀ".contains(c) { 'l' } else { c })
        .flat_map(char::to_lowercase)
        .collect()
}
struct Word {
    key: String,
    loose: String,
    replacement: Option<String>,
    pattern: Regex,
}
pub struct Ads {
    words: Vec<Word>,
    allow: Vec<Word>,
    replace: bool,
    fallback: String,
}
fn words(raw: &str) -> Result<Vec<Word>> {
    ensure!(raw.len() <= 32768, "词表过长");
    let mut out = vec![];
    for entry in raw.split(['\n', ',', '，']).map(str::trim) {
        let (word, replacement) = entry
            .split_once(['=', '＝'])
            .map_or((entry, None), |(k, v)| {
                (k.trim(), Some(v.trim().to_string()))
            });
        let key = folded(word, false);
        if key.is_empty() {
            continue;
        }
        ensure!(
            key.chars().count() <= 128 && out.len() < 512,
            "最多 512 个词，每个词最多 128 字"
        );
        let rx = word
            .nfkc()
            .filter(|c| strip(*c))
            .map(|c| {
                let chars = if "Il1|ǀ".contains(c) {
                    "Il1|ǀ".into()
                } else {
                    format!("{}{}", c.to_lowercase(), c.to_uppercase())
                };
                let full = chars
                    .chars()
                    .filter(|ch| ch.is_ascii_graphic())
                    .filter_map(|ch| char::from_u32(ch as u32 + 0xfee0))
                    .collect::<String>();
                format!("[{}]", regex::escape(&format!("{chars}{full}")))
            })
            .collect::<Vec<_>>()
            .join(r"[\s\p{Cf}]*");
        out.push(Word {
            key,
            loose: folded(word, true),
            replacement,
            pattern: Regex::new(&rx)?,
        });
    }
    out.sort_by_key(|w| std::cmp::Reverse(w.key.chars().count()));
    Ok(out)
}
impl Ads {
    pub fn new(v: &V) -> Result<Self> {
        Ok(Self {
            words: words(&text(v, "ad_keywords"))?,
            allow: words(&text(v, "ad_whitelist"))?,
            replace: matches!(text(v, "ad_action").as_str(), "replace" | "rename"),
            fallback: text(v, "ad_action_text"),
        })
    }
    // None is an ordinary item, an empty replacement skips the entire subtree.
    pub fn target(&self, name: &str, dir: bool) -> Option<String> {
        let exact = folded(name, false);
        let loose = folded(name, true);
        let hit = |w: &Word| exact.contains(&w.key) || loose.contains(&w.loose);
        if self.allow.iter().any(hit) {
            return None;
        }
        let hits = self.words.iter().filter(|w| hit(w)).collect::<Vec<_>>();
        if hits.is_empty() {
            return None;
        }
        if !self.replace {
            return Some(String::new());
        }
        let mut new = name.to_owned();
        if hits.iter().any(|x| x.replacement.is_none()) && !self.fallback.trim().is_empty() {
            new = self.fallback.trim().to_owned();
            if let Some((stem, ext)) = name.rsplit_once('.')
                && !dir
                && !stem.is_empty()
                && !ext.is_empty()
                && ext.len() <= 8
                && !new
                    .to_lowercase()
                    .ends_with(&format!(".{}", ext.to_lowercase()))
            {
                new.push('.');
                new.push_str(ext)
            }
        } else {
            for w in hits {
                new = w
                    .pattern
                    .replace_all(
                        &new,
                        regex::NoExpand(w.replacement.as_deref().unwrap_or("")),
                    )
                    .into_owned()
            }
        }
        if !dir
            && new
                .trim()
                .rsplit_once('.')
                .is_some_and(|(s, _)| s.trim().is_empty())
        {
            return Some(String::new());
        }
        Some(
            new.replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], "_")
                .trim()
                .trim_matches('.')
                .trim()
                .to_owned(),
        )
    }
}
pub fn apply(name: &str, rules: &[V]) -> Result<String> {
    let mut n = name.to_owned();
    for rule in rules {
        if rule["enabled"] == 0 || rule["enabled"] == false {
            continue;
        }
        let k = text(rule, "pattern");
        let r = text(rule, "replacement");
        match text(rule, "rule_type").as_str() {
            "prefix" => n.insert_str(0, &r),
            "suffix" => n.insert_str(n.rfind('.').filter(|i| *i > 0).unwrap_or(n.len()), &r),
            _ if k.is_empty() => {}
            "replace" => n = n.replace(&k, &r),
            "remove" => n = n.replace(&k, ""),
            "regex" => {
                let rx = Regex::new(&k)?;
                static BACKREF: std::sync::LazyLock<Regex> =
                    std::sync::LazyLock::new(|| Regex::new(r"\\([0-9]+)").unwrap());
                let r = BACKREF.replace_all(&r, "$$${1}");
                n = rx.replace_all(&n, r.as_ref()).into_owned()
            }
            _ => bail!("未知改名规则"),
        }
        ensure!(n.len() <= 4096, "重命名结果过长");
    }
    let result = if n.trim().is_empty() { name } else { n.trim() };
    valid_name(result)?;
    Ok(result.to_string())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filters() -> Result<()> {
        let a = Ads::new(
            &json!({"ad_keywords":"lxwx=,广告=正片,关注","ad_whitelist":"保留","ad_action":"replace","ad_action_text":"资料"}),
        )?;
        assert_eq!(
            a.target("Ｉ x\u{200b}wx广告.mkv", false).unwrap(),
            "正片.mkv"
        );
        assert_eq!(a.target("关注.mp4", false).unwrap(), "资料.mp4");
        assert_eq!(a.target("广告保留", true), None);
        assert_eq!(a.target("lxwx.mp4", false).unwrap(), "");
        assert_eq!(
            apply(
                "test1.mp4",
                &[
                    json!({"rule_type":"regex","pattern":"test(\\d)","replacement":"第\\1集"}),
                    json!({"rule_type":"suffix","replacement":"完"})
                ]
            )?,
            "第1集完.mp4"
        );
        Ok(())
    }
}
