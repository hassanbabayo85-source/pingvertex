use domain::entities::{CreateHelpArticle, CreateHelpCategory, HelpArticle, HelpCategory};
use domain::enums::HelpArticleStatus;
use domain::shared::ids::{HelpArticleId, HelpCategoryId};

#[test]
fn help_category_accepts_valid_input() {
    let category = HelpCategory::create(CreateHelpCategory {
        id: HelpCategoryId::new(),
        name: "Getting Started".into(),
        slug: "getting-started".into(),
        description: "Intro".into(),
        sort_order: 1,
    })
    .unwrap();
    assert_eq!(category.name, "Getting Started");
}

#[test]
fn help_category_rejects_empty_name() {
    let result = HelpCategory::create(CreateHelpCategory {
        id: HelpCategoryId::new(),
        name: "".into(),
        slug: "x".into(),
        description: "".into(),
        sort_order: 0,
    });
    assert!(matches!(
        result,
        Err(domain::errors::DomainError::EmptyHelpCategoryName)
    ));
}

#[test]
fn help_article_accepts_valid_input() {
    let article = HelpArticle::create(CreateHelpArticle {
        id: HelpArticleId::new(),
        category_id: HelpCategoryId::new(),
        title: "Monitor".into(),
        slug: "monitor".into(),
        content: "How to monitor".into(),
        status: HelpArticleStatus::Published,
    })
    .unwrap();
    assert_eq!(article.status, HelpArticleStatus::Published);
}

#[test]
fn help_article_rejects_empty_title() {
    let result = HelpArticle::create(CreateHelpArticle {
        id: HelpArticleId::new(),
        category_id: HelpCategoryId::new(),
        title: "".into(),
        slug: "x".into(),
        content: "content".into(),
        status: HelpArticleStatus::Draft,
    });
    assert!(matches!(
        result,
        Err(domain::errors::DomainError::EmptyHelpArticleTitle)
    ));
}

#[test]
fn help_center_domain_timestamps_preserve_legacy_json() {
    use shared::time::Timestamp;

    let created = Timestamp::from_unix_timestamp_nanos(100_000_000).unwrap();

    let modified = Timestamp::from_unix_timestamp_nanos(1_123_400_000).unwrap();

    let mut category = HelpCategory::create(CreateHelpCategory {
        id: HelpCategoryId::new(),
        name: "Getting Started".into(),
        slug: "getting-started".into(),
        description: "Monitor setup".into(),
        sort_order: 1,
    })
    .unwrap();

    category.created_at = created;
    category.updated_at = modified;

    let mut article = HelpArticle::create(CreateHelpArticle {
        id: HelpArticleId::new(),
        category_id: category.id,
        title: "Create a monitor".into(),
        slug: "create-monitor".into(),
        content: "Create your first monitor".into(),
        status: HelpArticleStatus::Published,
    })
    .unwrap();

    article.created_at = created;
    article.updated_at = modified;

    let category_json = serde_json::to_value(&category).unwrap();
    let article_json = serde_json::to_value(&article).unwrap();

    for json in [&category_json, &article_json] {
        assert_eq!(json["created_at"], "1970-01-01T00:00:00.100Z");

        assert_eq!(json["updated_at"], "1970-01-01T00:00:01.123400Z");
    }

    let decoded_category: HelpCategory = serde_json::from_value(category_json).unwrap();

    let decoded_article: HelpArticle = serde_json::from_value(article_json).unwrap();

    assert_eq!(decoded_category.created_at, created);
    assert_eq!(decoded_category.updated_at, modified);
    assert_eq!(decoded_article.created_at, created);
    assert_eq!(decoded_article.updated_at, modified);
}
