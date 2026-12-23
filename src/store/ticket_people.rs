use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    Assignee,
    Reviewer,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::Assignee => "assignee",
            Self::Reviewer => "reviewer",
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            Self::Assignee => "assignment",
            Self::Reviewer => "review",
        }
    }

    pub fn event(self) -> &'static str {
        match self {
            Self::Assignee => "assignees_changed",
            Self::Reviewer => "reviewers_changed",
        }
    }
}

pub(super) fn add(ctx: &Ctx, ticket: i64, role: Role, users: impl IntoIterator<Item = i64>) -> Res<Vec<i64>> {
    let mut insert = ctx.tx.prepare_cached(
        "INSERT INTO ticket_people(ticket_id, user_id, role) VALUES (?1, ?2, ?3)
         ON CONFLICT(ticket_id, role, user_id) DO NOTHING",
    )?;
    let mut added = Vec::new();
    for user in users {
        if insert.execute(params![ticket, user, role.name()])? != 0 {
            added.push(user);
        }
    }
    Ok(added)
}

pub(super) fn remove(ctx: &Ctx, ticket: i64, role: Role, users: impl IntoIterator<Item = i64>) -> Res<Vec<i64>> {
    let mut delete = ctx.tx.prepare_cached("DELETE FROM ticket_people WHERE ticket_id = ?1 AND user_id = ?2 AND role = ?3")?;
    let mut removed = Vec::new();
    for user in users {
        if delete.execute(params![ticket, user, role.name()])? != 0 {
            removed.push(user);
        }
    }
    Ok(removed)
}

pub(super) fn names(ctx: &Ctx, users: &[i64]) -> Res<Vec<String>> {
    let mut name = ctx.tx.prepare_cached("SELECT name FROM users WHERE id = ?1")?;
    users.iter().map(|id| Ok(name.query_row([id], |r| r.get(0))?)).collect()
}

pub(super) fn filter(ctx: &Ctx, args: &Args, filter: &mut Filter, include_messages: bool) -> Res<()> {
    for role in [Role::Assignee, Role::Reviewer] {
        if let Some(name) = args.opt(role.name()) {
            let exists = format!("EXISTS (SELECT 1 FROM ticket_people p WHERE p.ticket_id = t.id AND p.role = '{}' AND p.user_id = ?)", role.name());
            let condition = if include_messages { format!("(d.kind = 'message' OR {exists})") } else { exists };
            filter.and(&condition, ctx.user_id(name)?);
        }
    }
    Ok(())
}
