//! Local, bounded lexical recall for Chinese questions. Quotes force a literal
//! search. Identifiers in a mixed-language question remain mandatory.
use std::collections::HashSet;

const INTENT: &[&str] = &[
    "为什么",
    "怎么",
    "如何",
    "怎样",
    "哪些",
    "哪里",
    "哪儿",
    "哪种",
    "哪个",
    "什么",
    "是否",
    "能否",
    "有没有",
    "怎么办",
    "多久",
    "何时",
    "为啥",
    "谁",
    "几次",
];
const FILLERS: &[&str] = &[
    "请问",
    "麻烦",
    "帮我",
    "我想",
    "应该",
    "怎样",
    "可以",
    "如何",
    "需要",
    "能不能",
    "一下",
    "时候",
    "能否",
    "的话",
    "为什么",
    "在哪",
    "想要",
    "的是",
    "请",
    "吗",
    "呢",
    "了",
];
// Symmetric vocabulary, independent of the current library. Aliases from the
// actual notes are scored as metadata, not added to an unrelated query.
const VARIANTS: &[&[&str]] = &[
    &["发布", "上线", "发版"],
    &["暗色", "深色", "夜间"],
    &["放大", "调大", "增大"],
    &["侧边栏", "侧栏", "边栏"],
    &["固定", "图钉", "置顶"],
    &["联网", "重连", "恢复连接"],
    &["断网", "离线", "断线"],
    &["丢失", "消失", "不见"],
    &["关掉", "关闭"],
    &["修改", "改动", "编辑"],
    &["回滚", "回退", "还原"],
    &["失败", "报错", "错误"],
    &["配置", "设置"],
    &["登录", "登陆"],
    &["搜索", "查找", "检索"],
    &["删除", "移除"],
    &["快捷键", "热键"],
    &["评审", "审查", "审核"],
    &["缓存", "快取"],
    &["验收", "验证", "复测"],
];

fn han(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{9fff}' | '\u{20000}'..='\u{323af}')
}

#[derive(Debug)]
pub(crate) struct Question {
    original: String,
    exact: Vec<String>,
    pub terms: Vec<String>,
    variants_at: usize,
}

impl Question {
    pub fn parse(text: &str) -> Option<Self> {
        if text.len() > 768
            || !text.chars().any(han)
            || !(text.ends_with(['?', '？', '吗', '呢']) || INTENT.iter().any(|w| text.contains(w)))
        {
            return None;
        }
        let original = text.to_lowercase();
        let mut reduced = original.clone();
        for stop in INTENT.iter().chain(FILLERS) {
            reduced = reduced.replace(stop, " ");
        }
        let mut terms = vec![];
        let mut seen = HashSet::new();
        let mut exact = Vec::new();
        // Preserve error codes, file names, paths and function names as units.
        for id in original.split(|c: char| !c.is_ascii_alphanumeric() && !"_./-+#".contains(c)) {
            let id = id.trim_matches(['.', '/', '-']);
            if id.len() >= 2
                && id.chars().any(|c| c.is_ascii_alphanumeric())
                && seen.insert(id.to_owned())
            {
                exact.push(id.to_owned());
                terms.push(id.to_owned());
            }
        }
        // Keep the noun following a count intact ("两台设备" → "设备").
        // Do not strip the same character inside words such as "平台".
        let mut previous = ' ';
        reduced = reduced
            .chars()
            .map(|ch| {
                let unit = "一二两三四五六七八九十几每".contains(previous)
                    && "台个篇份次条种".contains(ch);
                previous = ch;
                if unit { ' ' } else { ch }
            })
            .collect();
        for run in reduced.split(|c| !han(c)).filter(|s| !s.is_empty()) {
            let chars: Vec<_> = run.chars().collect();
            if chars.len() < 2 {
                continue;
            }
            if chars.len() <= 10 && seen.insert(run.to_owned()) {
                terms.push(run.to_owned())
            }
            // Adjacent pairs also find unknown project vocabulary. A single
            // filtered index pass is used instead of one LIKE scan per pair.
            for pair in chars.windows(2) {
                let word: String = pair.iter().collect();
                if ![
                    "然后", "先把", "该在", "以后", "之后", "之前", "这个", "那个", "一个", "应该",
                    "后该", "要做", "前要",
                ]
                .contains(&word.as_str())
                    && !word.contains('的')
                    && seen.insert(word.clone())
                {
                    terms.push(word);
                }
                if terms.len() >= 48 {
                    break;
                }
            }
            if terms.len() >= 48 {
                break;
            }
        }
        let variants_at = terms.len();
        for group in VARIANTS {
            if group.iter().any(|variant| original.contains(variant)) {
                for variant in *group {
                    if seen.insert((*variant).to_owned()) {
                        terms.push((*variant).to_owned());
                    }
                }
            }
        }
        (!terms.is_empty()).then_some(Self {
            original,
            exact,
            terms,
            variants_at,
        })
    }

    pub fn score(&self, title: &str, aliases: &str, path: &str, tags: &str, body: &str) -> f64 {
        let title = title.to_lowercase();
        let aliases = aliases.to_lowercase();
        let path = path.to_lowercase();
        let tags = tags.to_lowercase();
        let body = body.to_lowercase();
        let strength = |term: &str| {
            if title.contains(term) {
                6.0
            } else if aliases.contains(term) {
                5.0
            } else if path.contains(term) {
                3.0
            } else if body.contains(term) {
                2.0
            } else if tags.contains(term) {
                1.0
            } else {
                0.0
            }
        };
        if self.exact.iter().any(|id| strength(id) == 0.0) {
            return 0.0;
        }
        let direct = strength(&self.original);
        let mut score = direct * 500.;
        let mut original_hit = direct > 0.;
        let mut metadata_hit = false;
        for (i, word) in self.terms.iter().enumerate() {
            let length = word.chars().count().clamp(2, 6) as f64;
            let weight = if i < self.variants_at { 1. } else { 0.68 };
            let hit = strength(word);
            original_hit |= i < self.variants_at && hit > 0.;
            metadata_hit |= hit >= 3.;
            score += hit * length * weight;
        }
        // A lone generic bigram in an unrelated long question is weak
        // evidence. A named entity, title or exact phrase is still useful.
        if self.exact.is_empty()
            && self.variants_at >= 4
            && (score < 6.0 || (!original_hit && !metadata_hit))
        {
            0.
        } else {
            score
        }
    }
}

/// Display contiguous runs rather than exposing bigrams from the scorer.
/// Only join adjacent terms if the longer phrase really occurs in *both*
/// the question and this field of the returned note.
pub(crate) fn matching_terms(
    query: &str,
    field: &str,
    terms: &[String],
    question: bool,
) -> Vec<String> {
    let mut out = Vec::<String>::new();
    for word in terms.iter().filter(|w| field.contains(w.as_str())) {
        if question
            && word.chars().count() == 2
            && let Some(last) = out.last_mut()
            && let Some(first) = word.chars().next().filter(|ch| han(*ch))
            && last.ends_with(first)
        {
            let joined = format!("{last}{}", &word[first.len_utf8()..]);
            if query.contains(&joined) && field.contains(&joined) {
                *last = joined;
                continue;
            }
        }
        if !out.iter().any(|s| s.contains(word)) {
            out.push(word.clone());
        }
    }
    out
}

/// Outer quotes select verbatim text, including for question-shaped titles.
pub(crate) fn verbatim(text: &str) -> Option<&str> {
    [('"', '"'), ('“', '”')].into_iter().find_map(|(a, b)| {
        text.strip_prefix(a)?
            .strip_suffix(b)
            .filter(|s| !s.trim().is_empty())
    })
}
