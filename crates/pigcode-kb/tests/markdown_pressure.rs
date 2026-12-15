//! An edit inside a closed fence or a list of alias links must not parse
//! ten thousand unrelated lines. Use a release build to measure this case.
use pigcode_kb::DocumentBuffer;
use std::time::Instant;

#[test]
#[ignore = "万行代码块和连续双链压力测试，单独执行"]
fn kb_markdown_boundaries_benchmark() {
    let links = (0..10_000)
        .map(|i| format!("第 {i} 项 · [[发布手册/第 {i} 版|说明]] 与 **复核** 记录。"))
        .collect::<Vec<_>>();
    for (label, source, index) in [
        (
            "代码块",
            format!("## 摘要\n~~~txt\n内容\n~~~\n\n{}", links[5..].join("\n")),
            1,
        ),
        ("连续双链", links.join("\n"), 5000),
    ] {
        let mut doc = DocumentBuffer::from_markdown(&source);
        let block = &doc.blocks()[index];
        let id = block.id;
        let mut expected = block.raw.clone();
        let before = expected.clone();
        let offset = expected.find("\n~~~").unwrap_or(expected.len());
        let mut samples = Vec::with_capacity(120);
        assert_eq!(source.split('\n').count(), 10_000);
        for i in 0..120 {
            let at = offset + i * "字".len();
            expected.insert(at, '字');
            let start = Instant::now();
            doc.replace_block_raw(id, &expected, Some(at + "字".len()))
                .unwrap();
            samples.push(start.elapsed().as_micros());
        }
        assert_eq!(doc.to_markdown(), source.replacen(&before, &expected, 1));
        assert_eq!(doc.undo_len(), 120);
        println!(
            "[KB-RUNE] {}",
            serde_json::json!({"phase":label,"block":index,"n":samples.len(),"editUs":samples})
        );
    }
}
