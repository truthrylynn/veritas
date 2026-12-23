pub fn greeting() -> &'static str {
    "Hello"
}

fn main() {
    println!("{}", greeting());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greeting_is_hello() {
        assert_eq!(greeting(), "Hello");
    }

    #[test]
    fn greeting_has_no_surrounding_whitespace_and_len_5() {
        assert_eq!(greeting(), greeting().trim());
        assert_eq!(greeting().len(), 5);
    }

    #[test]
    fn greeting_is_case_sensitive() {
        assert_ne!(greeting(), "hello");
        assert_ne!(greeting(), "HELLO");
        assert_eq!(greeting(), "Hello");
    }
}
