use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "tactics")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(unique)]
    pub slug: String,
    pub title: String,
    pub archetype: String,
    #[sea_orm(column_type = "JsonBinary")]
    pub initial_balls: Json,
    pub cue_ball_in_hand: bool,
    pub ball_count: i16,
    pub par_shots: i16,
    pub time_limit_secs: i16,
    #[sea_orm(column_type = "JsonBinary")]
    pub tags: Json,
    pub seed_rating: i32,
    pub rating: i32,
    #[sea_orm(column_type = "Double")]
    pub rating_deviation: f64,
    pub attempts_count: i32,
    pub solves_count: i32,
    pub created_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(has_many = "super::tactic_attempts::Entity")]
    TacticAttempts,
    #[sea_orm(has_many = "super::tactic_runs::Entity")]
    TacticRuns,
}

impl Related<super::tactic_attempts::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::TacticAttempts.def()
    }
}

impl Related<super::tactic_runs::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::TacticRuns.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}