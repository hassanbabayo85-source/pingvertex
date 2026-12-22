use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct HelpCategoryResponse {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub sort_order: i32,
}

#[derive(Debug, Serialize)]
pub struct HelpArticleResponse {
    pub id: String,
    pub category_id: String,
    pub title: String,
    pub slug: String,
    pub content: String,
    pub status: String,
    #[serde(serialize_with = "shared::time::rfc3339::serialize_numeric_offset")]
    pub created_at: shared::time::Timestamp,
    #[serde(serialize_with = "shared::time::rfc3339::serialize_numeric_offset")]
    pub updated_at: shared::time::Timestamp,
}

impl From<domain::entities::HelpCategory> for HelpCategoryResponse {
    fn from(c: domain::entities::HelpCategory) -> Self {
        Self {
            id: c.id.0.to_string(),
            name: c.name,
            slug: c.slug,
            description: c.description,
            sort_order: c.sort_order,
        }
    }
}

impl From<domain::entities::HelpArticle> for HelpArticleResponse {
    fn from(a: domain::entities::HelpArticle) -> Self {
        Self {
            id: a.id.0.to_string(),
            category_id: a.category_id.0.to_string(),
            title: a.title,
            slug: a.slug,
            content: a.content,
            status: a.status.as_str().to_string(),
            created_at: a.created_at,
            updated_at: a.updated_at,
        }
    }
}

#[cfg(test)]
mod timestamp_tests {
    use super::*;
    use domain::entities::{CreateHelpArticle, HelpArticle};
    use domain::enums::HelpArticleStatus;
    use domain::shared::ids::{HelpArticleId, HelpCategoryId};
    use shared::time::Timestamp;

    #[test]
    fn help_article_response_preserves_legacy_numeric_utc_offset() {
        let mut article = HelpArticle::create(CreateHelpArticle {
            id: HelpArticleId::new(),
            category_id: HelpCategoryId::new(),
            title: "Getting started".into(),
            slug: "getting-started".into(),
            content: "Monitor setup".into(),
            status: HelpArticleStatus::Published,
        })
        .unwrap();

        article.created_at = Timestamp::from_unix_timestamp_nanos(100_000_000).unwrap();

        article.updated_at = Timestamp::from_unix_timestamp_nanos(1_123_400_000).unwrap();

        let json = serde_json::to_value(HelpArticleResponse::from(article)).unwrap();

        assert_eq!(json["created_at"], "1970-01-01T00:00:00.100+00:00");

        assert_eq!(json["updated_at"], "1970-01-01T00:00:01.123400+00:00");
    }
}
