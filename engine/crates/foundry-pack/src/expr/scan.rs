/// The length of `[a-zA-Z_][a-zA-Z0-9_-]*` at the start of `bytes`: a node id or an input name.
pub(crate) fn id_len(bytes: &[u8]) -> usize {
    match bytes.first() {
        Some(first) if first.is_ascii_alphabetic() || *first == b'_' => {
            1 + bytes[1..]
                .iter()
                .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_' || **b == b'-')
                .count()
        }
        _ => 0,
    }
}

/// The length of `[a-zA-Z_][a-zA-Z0-9_]*` at the start of `bytes`: one output field.
pub(crate) fn field_len(bytes: &[u8]) -> usize {
    match bytes.first() {
        Some(first) if first.is_ascii_alphabetic() || *first == b'_' => {
            1 + bytes[1..]
                .iter()
                .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_')
                .count()
        }
        _ => 0,
    }
}

/// The length of `F(?:\.F)*` at the start of `bytes`: a dotted output path.
pub(crate) fn path_len(bytes: &[u8]) -> usize {
    let mut len = field_len(bytes);
    if len == 0 {
        return 0;
    }
    while bytes.get(len) == Some(&b'.') {
        let next = field_len(&bytes[len + 1..]);
        if next == 0 {
            break;
        }
        len += 1 + next;
    }
    len
}

/// A `$node.output` or `$node.output.a.b` reference found in a text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutputRef<'a> {
    /// How many bytes the reference takes.
    pub len: usize,
    /// The node id.
    pub id: &'a str,
    /// The dotted field path, when the reference names one.
    pub field: Option<&'a str>,
}

/// Matches `\$(ID)\.output(?:\.(PATH))?` at byte `at` of `text`.
pub(crate) fn output_ref_at(text: &str, at: usize) -> Option<OutputRef<'_>> {
    let bytes = text.as_bytes();
    if bytes.get(at) != Some(&b'$') {
        return None;
    }
    let id_start = at + 1;
    let id = id_len(&bytes[id_start..]);
    if id == 0 {
        return None;
    }
    let mut end = id_start + id;
    if !bytes[end..].starts_with(b".output") {
        return None;
    }
    end += ".output".len();
    let mut field = None;
    if bytes.get(end) == Some(&b'.') {
        let path = path_len(&bytes[end + 1..]);
        if path > 0 {
            field = Some(&text[end + 1..end + 1 + path]);
            end += 1 + path;
        }
    }
    Some(OutputRef {
        len: end - at,
        id: &text[id_start..id_start + id],
        field,
    })
}

/// Matches `\$INPUTS\.(NAME)` at byte `at`: the length of the match and the input name.
pub(crate) fn inputs_ref_at(text: &str, at: usize) -> Option<(usize, &str)> {
    let rest = text.get(at..)?.strip_prefix("$INPUTS.")?;
    let name = id_len(rest.as_bytes());
    (name > 0).then(|| ("$INPUTS.".len() + name, &rest[..name]))
}

/// The input a text names when it is exactly one `$INPUTS.<name>` after trimming.
///
/// Follows `parseWholeInputsRef` in `output-ref.ts`.
pub(crate) fn whole_inputs_ref(text: &str) -> Option<&str> {
    let text = crate::json::js_trim(text);
    match inputs_ref_at(text, 0) {
        Some((len, name)) if len == text.len() => Some(name),
        _ => None,
    }
}

/// The node and field a text names when it is exactly one `$node.output[.path]` after trimming.
///
/// Follows `parseWholeOutputRef` in `output-ref.ts`.
pub(crate) fn whole_output_ref(text: &str) -> Option<(&str, Option<&str>)> {
    let text = crate::json::js_trim(text);
    match output_ref_at(text, 0) {
        Some(found) if found.len == text.len() => Some((found.id, found.field)),
        _ => None,
    }
}

/// Every `$INPUTS.<name>` a text reads, in order, repeats included.
pub(crate) fn input_refs(text: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut at = 0;
    while let Some(found) = text[at..].find('$') {
        let position = at + found;
        match inputs_ref_at(text, position) {
            Some((len, name)) => {
                names.push(name);
                at = position + len;
            }
            None => at = position + 1,
        }
    }
    names
}

/// Every `$node.output[.path]` a text reads, in order, with the byte each starts at.
pub(crate) fn output_refs(text: &str) -> Vec<(usize, OutputRef<'_>)> {
    let mut refs = Vec::new();
    let mut at = 0;
    while let Some(found) = text[at..].find('$') {
        let position = at + found;
        match output_ref_at(text, position) {
            Some(reference) => {
                refs.push((position, reference));
                at = position + reference.len;
            }
            None => at = position + 1,
        }
    }
    refs
}

/// Replaces every `$INPUTS.<name>` with what `replace` returns for the name; `None` leaves the
/// reference standing.
pub(crate) fn replace_input_refs(
    text: &str,
    mut replace: impl FnMut(&str) -> Option<String>,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut at = 0;
    while let Some(found) = text[at..].find('$') {
        let position = at + found;
        match inputs_ref_at(text, position) {
            Some((len, name)) => {
                if let Some(value) = replace(name) {
                    out.push_str(&text[copied..position]);
                    out.push_str(&value);
                    copied = position + len;
                }
                at = position + len;
            }
            None => at = position + 1,
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// Renames the node of every `$<id>.output` and `$<id>.execution.checkoutStart` in a text.
///
/// Follows `renameOutputRefs` in the workflow contract.
pub(crate) fn rename_output_refs(text: &str, rename: &dyn Fn(&str) -> String) -> String {
    rename_ids(text, rename, |after| {
        after.starts_with(".output") || after.starts_with(".execution.checkoutStart")
    })
}

/// Renames the node of every `$<id>` that a `.` and a name start follow, the reference shape
/// of a `when:` condition (`$node.output.x`, `$node.field`).
pub(crate) fn rename_when_refs(text: &str, rename: &dyn Fn(&str) -> String) -> String {
    rename_ids(text, rename, |after| {
        let bytes = after.as_bytes();
        bytes.first() == Some(&b'.')
            && bytes
                .get(1)
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
    })
}

fn rename_ids(
    text: &str,
    rename: &dyn Fn(&str) -> String,
    follows: impl Fn(&str) -> bool,
) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut at = 0;
    while let Some(found) = text[at..].find('$') {
        let position = at + found;
        let id = id_len(&bytes[position + 1..]);
        let end = position + 1 + id;
        if id > 0 && follows(&text[end..]) {
            out.push_str(&text[copied..=position]);
            out.push_str(&rename(&text[position + 1..end]));
            copied = end;
            at = end;
        } else {
            at = position + 1;
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// Names close to `name`, nearest first, at most three.
///
/// Follows `findSimilar` in the workflow contract.
pub fn find_similar(name: &str, candidates: &[String]) -> Vec<String> {
    let lowered: Vec<u16> = name.to_lowercase().encode_utf16().collect();
    let threshold = std::cmp::max(
        2,
        (name.encode_utf16().count() as f64 * 0.3).floor() as usize,
    );
    let mut scored: Vec<(usize, &String)> = candidates
        .iter()
        .map(|candidate| {
            let other: Vec<u16> = candidate.to_lowercase().encode_utf16().collect();
            (levenshtein(&lowered, &other), candidate)
        })
        .filter(|(distance, _)| *distance <= threshold && *distance > 0)
        .collect();
    scored.sort_by_key(|(distance, _)| *distance);
    scored
        .into_iter()
        .take(3)
        .map(|(_, candidate)| candidate.clone())
        .collect()
}

fn levenshtein(a: &[u16], b: &[u16]) -> usize {
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, left) in a.iter().enumerate() {
        let mut current = vec![i + 1];
        for (j, right) in b.iter().enumerate() {
            let cost = usize::from(left != right);
            current.push(
                (previous[j + 1] + 1)
                    .min(current[j] + 1)
                    .min(previous[j] + cost),
            );
        }
        previous = current;
    }
    previous[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_refs_match_like_the_reference_pattern() {
        let found = output_ref_at("$a-b.output.x.y z", 0);
        assert_eq!(
            found,
            Some(OutputRef {
                len: 15,
                id: "a-b",
                field: Some("x.y")
            })
        );
        assert_eq!(output_ref_at("$a.outputs", 0).map(|r| r.len), Some(9));
        // A dot that no field follows stays outside the reference.
        assert_eq!(
            output_ref_at("$a.output.", 0),
            Some(OutputRef {
                len: 9,
                id: "a",
                field: None
            })
        );
        assert_eq!(output_ref_at("$a.output.5", 0).and_then(|r| r.field), None);
        assert_eq!(output_ref_at("$a.out", 0), None);
        assert_eq!(output_ref_at("$1a.output", 0), None);
    }

    #[test]
    fn whole_references_are_recognised_after_trimming() {
        assert_eq!(whole_inputs_ref("  $INPUTS.land-on\n"), Some("land-on"));
        assert_eq!(whole_inputs_ref("$INPUTS.a b"), None);
        assert_eq!(
            whole_output_ref(" $n.output.a.b "),
            Some(("n", Some("a.b")))
        );
        assert_eq!(whole_output_ref("$n.output and more"), None);
    }

    #[test]
    fn renames_touch_only_references() {
        let rename = |id: &str| format!("blk__{id}");
        assert_eq!(
            rename_output_refs("$a.output $a.other $b.output.x $$", &rename),
            "$blk__a.output $a.other $blk__b.output.x $$"
        );
        assert_eq!(
            rename_when_refs("$a.state == 'x' && $b.output.y > 1", &rename),
            "$blk__a.state == 'x' && $blk__b.output.y > 1"
        );
    }

    #[test]
    fn similar_names_are_ranked_by_distance() {
        let candidates = vec![
            "item".to_string(),
            "items".to_string(),
            "answers".to_string(),
        ];
        assert_eq!(
            find_similar("itm", &candidates),
            vec!["item".to_string(), "items".to_string()]
        );
        assert!(find_similar("item", &["item".to_string()]).is_empty());
    }
}
