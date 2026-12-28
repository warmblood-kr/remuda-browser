// Both native adapters exercise the observable part of the replay contract.
pub struct Review {
    pub cancelled: bool,
    pub reads: u64,
    pub document_focus: bool,
}

pub fn cases() -> impl Iterator<Item = Review> {
    [
        include_str!("review-return.json"),
        include_str!("review-cancel.json"),
    ]
    .into_iter()
    .map(|json| {
        let case: serde_json::Value = serde_json::from_str(json).unwrap();
        let steps = case["steps"].as_array().unwrap();
        let count = |command: &str| {
            steps
                .iter()
                .filter(|step| step["expect"]["command"] == command)
                .count()
        };
        let cancelled = steps.iter().any(|s| s["event"] == "review.cancelled");
        assert_eq!(
            cancelled,
            steps.iter().any(|s| s["event"] == "review.late_ready")
        );
        assert_eq!(steps.last().unwrap()["expect"]["command"], "restore_origin");
        assert_eq!(count("review.restore_origin"), 1);
        Review {
            cancelled,
            reads: count("review.read") as u64,
            document_focus: count("review.focus_document") == 1,
        }
    })
}
