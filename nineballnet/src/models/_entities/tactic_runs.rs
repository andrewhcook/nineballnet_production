use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq, Serialize, Deserialize)]
#[sea_orm(table_name = "tactic_runs")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub user_id: i32,
    pub mode: String,
    pub status: String,
    pub score: i32,
    pub remaining_ms: Option<i32>,
    pub remaining_shots: Option<i32>,
    pub current_tactic_id: Option<Uuid>,
    pub created_at: DateTimeWithTimeZone,
    pub ended_at: Option<DateTimeWithTimeZone>,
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
        from = "Column::CurrentTacticId",
        to = "super::tactics::Column::Id",
        on_update = "NoAction",
        on_delete = "SetNull"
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