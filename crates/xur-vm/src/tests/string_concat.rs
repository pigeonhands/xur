//! `+` on strings.

use super::run;

#[test]
fn strings_are_joined_end_to_end() {
    let src = r#"
        fn main() {
            let parts = ["", "a", "héllo", "日本", "🙂"];
            let joined = "";
            for part in parts { joined = joined + part + ""; }
            std::io::println("{} {} {}", joined, joined.len(), "" + "");
        }"#;
    assert_eq!(run(src).unwrap(), "ahéllo日本🙂 9 \n");
}
