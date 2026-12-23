use super::*;

pub(super) enum DueReviewClaim {
    Room(String, rooms::StagnationReviewClaim),
    Goal(String, group_work::GoalReviewClaim),
}

impl DueReviewClaim {
    pub(super) fn auth(&self) -> Value {
        match self {
            Self::Room(_, c) => c.auth.clone(),
            Self::Goal(_, c) => c.auth.clone(),
        }
    }
}

impl Account {
    pub(super) fn claim_any_due_review(&mut self) -> Option<DueReviewClaim> {
        let now_ms = now();
        let room_ids: Vec<String> = self
            .room_stagnation
            .iter()
            .filter(|(_, t)| {
                (t.review_pending && !t.review_in_flight)
                    || (t.review_in_flight && now_ms >= t.review_deadline)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for room_id in room_ids {
            if let Some(claim) = self.claim_stagnation_review(&room_id) {
                return Some(DueReviewClaim::Room(room_id, claim));
            }
        }
        let goal_ids: Vec<String> = self
            .room_goal_review
            .iter()
            .filter(|(_, r)| {
                (r.review_pending && !r.review_in_flight)
                    || (r.review_in_flight && now_ms >= r.review_deadline)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for room_id in goal_ids {
            if let Some(claim) = self.claim_goal_stagnation_review(&room_id) {
                return Some(DueReviewClaim::Goal(room_id, claim));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_due_tracks_pending_and_in_flight_stagnation_reviews() {
        let mut a = Account::default();
        assert_eq!(a.next_due(), None);

        a.room_goal_review.insert(
            "r1".into(),
            group_work::RoomGoalReview {
                review_pending: true,
                review_in_flight: false,
                review_deadline: 50_000,
                ..Default::default()
            },
        );
        assert_eq!(a.next_due(), Some(0));

        a.room_goal_review.get_mut("r1").unwrap().review_pending = false;
        a.room_goal_review.get_mut("r1").unwrap().review_in_flight = true;
        assert_eq!(a.next_due(), Some(50_000));

        a.room_stagnation.insert(
            "r2".into(),
            rooms::RoomStagnation {
                review_pending: false,
                review_in_flight: true,
                review_deadline: 25_000,
                ..Default::default()
            },
        );
        assert_eq!(a.next_due(), Some(25_000));

        a.room_stagnation.clear();
        a.room_goal_review.clear();
        assert_eq!(a.next_due(), None);
    }
}
