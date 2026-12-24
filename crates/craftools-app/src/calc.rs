//! 搜索框快捷计算：安全解析算术表达式并格式化结果。
//!
//! 只在查询明显是数学表达式时触发（显式 `=` 开头，或包含至少一个二元运算符且
//! 全部字符都属于数字/运算符/函数名），避免把普通文件名（如 `C++`、`a-b`）误判为计算。
//! 解析采用递归下降，不执行任何动态代码；除零、溢出（NaN/Inf）与语法错误都返回 `None`。

fn normalize(expr: &str) -> String {
    let mut s = expr.trim().to_string();
    if let Some(rest) = s.strip_prefix('=') {
        s = rest.trim().to_string();
    }
    while s.ends_with('=') || s.ends_with('？') || s.ends_with('?') {
        s.pop();
        s = s.trim_end().to_string();
    }
    s.replace('×', "*")
        .replace('÷', "/")
        .replace('（', "(")
        .replace('）', ")")
}

/// 判断查询是否应作为计算表达式执行，并返回规整后的表达式。
pub fn math_query(query: &str) -> Option<String> {
    let raw = query.trim();
    let explicit = raw.starts_with('=');
    let expr = normalize(raw);
    if expr.is_empty() {
        return None;
    }
    const IDENTS: [&str; 14] = [
        "pi", "e", "sqrt", "abs", "sin", "cos", "tan", "ln", "log", "log10", "round", "floor",
        "ceil", "exp",
    ];
    let chars: Vec<char> = expr.chars().collect();
    let mut i = 0usize;
    let mut has_digit = false;
    let mut has_binary_op = false;
    let mut has_ident = false;
    let mut prev_was_op = true; // 开头或左括号后的 +/- 是一元符号，不算二元运算符
    let mut depth = 0i32;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_ascii_digit() {
            has_digit = true;
            prev_was_op = false;
            i += 1;
        } else if ch == '.' {
            prev_was_op = false;
            i += 1;
        } else if matches!(ch, '+' | '-' | '*' | '/' | '%' | '^') {
            if !prev_was_op {
                has_binary_op = true;
            }
            prev_was_op = true;
            i += 1;
        } else if ch == '(' {
            depth += 1;
            prev_was_op = true;
            i += 1;
        } else if ch == ')' {
            depth -= 1;
            if depth < 0 {
                return None;
            }
            prev_was_op = false;
            i += 1;
        } else if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect::<String>().to_ascii_lowercase();
            if !IDENTS.contains(&word.as_str()) {
                return None;
            }
            has_ident = true;
            prev_was_op = false;
        } else if ch.is_whitespace() {
            i += 1;
        } else {
            return None;
        }
    }
    if depth != 0 || !(has_digit || has_ident) {
        return None;
    }
    if !explicit && !(has_binary_op || has_ident) {
        return None;
    }
    // 函数/常量只有在表达式里出现括号或运算符时才触发，避免把普通英文单词当成数学。
    if has_ident && !has_binary_op && !expr.contains('(') && !explicit {
        return None;
    }
    Some(expr)
}

fn format_number(v: f64) -> String {
    if !v.is_finite() {
        return String::new();
    }
    let v = if v == 0.0 { 0.0 } else { v };
    if (v - v.round()).abs() < 1e-9 && v.abs() < 1e15 {
        return format!("{}", v.round() as i64);
    }
    let s = format!("{v:.10}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 求值并返回展示字符串；非表达式或错误返回 `None`。
pub fn evaluate(query: &str) -> Option<String> {
    let expr = math_query(query)?;
    let mut parser = Parser::new(&expr);
    let v = parser.parse_expr().ok()?;
    parser.skip_ws();
    if parser.pos < parser.bytes.len() {
        return None;
    }
    if !v.is_finite() {
        return None;
    }
    Some(format_number(v))
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn parse_expr(&mut self) -> Result<f64, ()> {
        let mut v = self.parse_term()?;
        loop {
            match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                    v += self.parse_term()?;
                }
                Some(b'-') => {
                    self.pos += 1;
                    v -= self.parse_term()?;
                }
                _ => return Ok(v),
            }
        }
    }

    fn parse_term(&mut self) -> Result<f64, ()> {
        let mut v = self.parse_unary()?;
        loop {
            match self.peek() {
                Some(b'*') => {
                    self.pos += 1;
                    v *= self.parse_unary()?;
                }
                Some(b'/') => {
                    self.pos += 1;
                    let d = self.parse_unary()?;
                    if d == 0.0 {
                        return Err(());
                    }
                    v /= d;
                }
                Some(b'%') => {
                    self.pos += 1;
                    let d = self.parse_unary()?;
                    if d == 0.0 {
                        return Err(());
                    }
                    v %= d;
                }
                _ => return Ok(v),
            }
        }
    }

    fn parse_unary(&mut self) -> Result<f64, ()> {
        match self.peek() {
            Some(b'+') => {
                self.pos += 1;
                self.parse_unary()
            }
            Some(b'-') => {
                self.pos += 1;
                Ok(-self.parse_unary()?)
            }
            _ => self.parse_power(),
        }
    }

    fn parse_power(&mut self) -> Result<f64, ()> {
        let base = self.parse_primary()?;
        if self.peek() == Some(b'^') {
            self.pos += 1;
            let exp = self.parse_unary()?;
            Ok(base.powf(exp))
        } else {
            Ok(base)
        }
    }

    fn parse_primary(&mut self) -> Result<f64, ()> {
        match self.peek() {
            Some(b'(') => {
                self.pos += 1;
                let v = self.parse_expr()?;
                if self.peek() != Some(b')') {
                    return Err(());
                }
                self.pos += 1;
                Ok(v)
            }
            Some(c) if c.is_ascii_digit() || c == b'.' => self.parse_number(),
            Some(c) if c.is_ascii_alphabetic() || c == b'_' => self.parse_ident(),
            _ => Err(()),
        }
    }

    fn parse_number(&mut self) -> Result<f64, ()> {
        self.skip_ws();
        let start = self.pos;
        let mut seen_dot = false;
        while let Some(&c) = self.bytes.get(self.pos) {
            if c.is_ascii_digit() {
                self.pos += 1;
            } else if c == b'.' && !seen_dot {
                seen_dot = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        let text = &self.src[start..self.pos];
        if text.is_empty() || text == "." {
            return Err(());
        }
        text.parse::<f64>().map_err(|_| ())
    }

    fn parse_ident(&mut self) -> Result<f64, ()> {
        self.skip_ws();
        let start = self.pos;
        while let Some(&c) = self.bytes.get(self.pos) {
            if c.is_ascii_alphanumeric() || c == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        let name = self.src[start..self.pos].to_ascii_lowercase();
        let constants = match name.as_str() {
            "pi" | "π" => Some(std::f64::consts::PI),
            "e" => Some(std::f64::consts::E),
            _ => None,
        };
        if let Some(v) = constants {
            // 常量后不能紧跟字母/数字（例如 e2 非法）。
            if self.peek().is_some_and(|c| c.is_ascii_alphanumeric()) {
                return Err(());
            }
            return Ok(v);
        }
        if self.peek() != Some(b'(') {
            return Err(());
        }
        self.pos += 1;
        let arg = self.parse_expr()?;
        if self.peek() != Some(b')') {
            return Err(());
        }
        self.pos += 1;
        match name.as_str() {
            "sqrt" => Ok(arg.sqrt()),
            "abs" => Ok(arg.abs()),
            "sin" => Ok(arg.sin()),
            "cos" => Ok(arg.cos()),
            "tan" => Ok(arg.tan()),
            "ln" => Ok(arg.ln()),
            "log" | "log10" => Ok(arg.log10()),
            "round" => Ok(arg.round()),
            "floor" => Ok(arg.floor()),
            "ceil" => Ok(arg.ceil()),
            "exp" => Ok(arg.exp()),
            _ => Err(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arithmetic_respects_precedence_parentheses_and_unary_minus() {
        assert_eq!(evaluate("1+2*3").as_deref(), Some("7"));
        assert_eq!(evaluate("(1+2)*3").as_deref(), Some("9"));
        assert_eq!(evaluate("-3 + 5").as_deref(), Some("2"));
        assert_eq!(evaluate("2^3^2").as_deref(), Some("512"));
        assert_eq!(evaluate("10 % 4").as_deref(), Some("2"));
        assert_eq!(evaluate("2 × 3 ÷ 4").as_deref(), Some("1.5"));
        assert_eq!(evaluate("=1+2=").as_deref(), Some("3"));
    }

    #[test]
    fn float_noise_is_trimmed_in_display_result() {
        assert_eq!(evaluate("0.1+0.2").as_deref(), Some("0.3"));
        assert_eq!(evaluate("1/3").as_deref(), Some("0.3333333333"));
        assert_eq!(evaluate("10/2").as_deref(), Some("5"));
    }

    #[test]
    fn functions_and_constants_are_supported() {
        assert_eq!(evaluate("sqrt(16)").as_deref(), Some("4"));
        assert_eq!(evaluate("abs(-5)+2").as_deref(), Some("7"));
        assert_eq!(evaluate("round(3.6)").as_deref(), Some("4"));
        assert_eq!(evaluate("=pi").as_deref(), Some("3.1415926536"));
    }

    #[test]
    fn plain_words_files_and_invalid_expressions_are_not_math_queries() {
        assert_eq!(math_query("claude"), None);
        assert_eq!(math_query("C++"), None);
        assert_eq!(math_query("report-2024"), None);
        assert_eq!(math_query("123"), None);
        assert_eq!(evaluate("1/0"), None);
        assert_eq!(evaluate("1+"), None);
        assert_eq!(evaluate("unknown(2)"), None);
        assert_eq!(math_query("unknown(2)"), None);
        assert_eq!(evaluate("1+2"), Some("3".to_string()));
    }
}
