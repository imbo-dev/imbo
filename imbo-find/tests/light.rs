//! What gets lit up in a message shown in pieces.

use imbo_find::Query;

fn lit<'a>(typed: &str, whole: &str, piece: &'a str) -> Vec<&'a str> {
    let q = Query::new(typed).unwrap();
    let mark = q.judge(whole).unwrap();
    q.light(&mark, piece)
        .into_iter()
        .map(|s| &piece[s])
        .collect()
}

#[test]
fn a_piece_is_lit_like_the_whole() {
    let whole = "灰度开到 30%，huidu 的开关在后端";
    assert_eq!(lit("灰度", whole, "灰度开到 30%"), ["灰度"]);
    // Written out in one paragraph, so the other's reading of it stays dark
    assert_eq!(lit("huidu", whole, "灰度开到 30%"), [""; 0]);
    assert_eq!(lit("huidu", whole, "huidu 的开关在后端"), ["huidu"]);
    assert_eq!(lit("huidu", "灰度开到 30%", "灰度开到 30%"), ["灰度"]);
}

#[test]
fn written_out_counts_inside_a_word_too() {
    assert_eq!(
        lit("pay", "Pay, repay", "Pay, repay and prepay"),
        ["Pay", "pay", "pay"]
    );
}

#[test]
fn a_slip_is_lit_only_where_nothing_better_was() {
    assert_eq!(
        lit("recieve", "they receive it", "they receive it"),
        ["receive"]
    );
    assert_eq!(lit("receive", "receive or recieve", "recieve"), [""; 0]);
}
