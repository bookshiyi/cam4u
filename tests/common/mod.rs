//! 源码扫描类门禁测试共用的词法辅助：跳过 raw string 与字符字面量。

/// 跳过 `r"..."`、`r#"..."#`、`br"..."` 等；返回终止符之后的字节位置。
pub(crate) fn skip_raw_string(bytes: &[u8], index: usize) -> Option<usize> {
    let mut cursor = index;
    if bytes.get(cursor) == Some(&b'b') {
        cursor += 1;
    }
    if bytes.get(cursor) != Some(&b'r') {
        return None;
    }
    cursor += 1;

    let mut hashes = 0;
    while bytes.get(cursor) == Some(&b'#') {
        hashes += 1;
        cursor += 1;
    }
    if bytes.get(cursor) != Some(&b'"') {
        return None;
    }
    cursor += 1;

    while cursor < bytes.len() {
        if bytes[cursor] == b'"' {
            let mut after = cursor + 1;
            let mut count = 0;
            while count < hashes && bytes.get(after) == Some(&b'#') {
                count += 1;
                after += 1;
            }
            if count == hashes {
                return Some(after);
            }
        }
        cursor += 1;
    }
    Some(bytes.len())
}

/// 跳过 `'x'`、`'\n'`、`'\''`、`b'"'` 等；生命周期（`'a`）留给调用方。
pub(crate) fn skip_char_literal(bytes: &[u8], index: usize) -> Option<usize> {
    let mut cursor = index + 1;
    if cursor >= bytes.len() {
        return None;
    }

    if bytes[cursor] == b'\\' {
        cursor += 1;
        while cursor < bytes.len() && cursor < index + 16 {
            if bytes[cursor] == b'\'' {
                return Some(cursor + 1);
            }
            cursor += 1;
        }
        return None;
    }

    if bytes.get(cursor + 1) == Some(&b'\'') {
        return Some(cursor + 2);
    }
    None
}
