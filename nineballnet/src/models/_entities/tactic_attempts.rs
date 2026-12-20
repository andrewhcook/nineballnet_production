use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq, Serialize, Deserialize)]
#[sea_orm(table_name = "tactic_attempts")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub user_id: i32,
    pub tactic_id: Uuid,
    pub mode: String,
    pub solved: bool,
    pub fail_reason: Option<String>,
    pub shots_taken: i16,
    pub elapsed_ms: i32,
    #[sea_orm(column_type = "JsonBinary")]
    pub shot_log: Json,
    pub player_rating_before: i32,
    pub player_rating_after: i32,
    pub tactic_rating_before: i32,
    pub tactic_rating_after: i32,
    pub created_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::users::Entity",
        from = "Column::UserId",
        to = "super::users::Column::Id",
        on_update = "NoAction",
        on_delete = "Cascade"
    )]
    Users,
    #[sea_orm(
        belongs_to = "super::tactics::Entity",
        from = "Column::TacticId",
        to = "super::tactics::Column::Id",
        on_update = "NoAction",
        on_delete = "Cascade"
    )]
    Tactics,
}

impl Related<super::users::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Users.def()
    }
}

impl Related<super::tactics::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Tactics.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}