//! Group Todos engine (`list | add | check | remove | clear`, 100-item cap, 200-char text cap).
use super::*;

pub(super) const MAX_ROOM_TODOS: usize = 100;
pub(super) const MAX_TODO_TEXT: usize = 200;

pub(super) fn parse_todo_action(
    ra: &Value,
    room_id: String,
    op: &str,
) -> Result<BotGroupTodoCommand> {
    if !matches!(op, "list" | "add" | "check" | "remove" | "clear") {
        return Err("unsupported todo action".into());
    }
    Ok(BotGroupTodoCommand {
        room_id,
        action: op.to_owned(),
        todo_id: opt_str_field(ra, "todo_id")?,
        text: opt_str_field(ra, "text")?,
        done: opt_bool_field(ra, "done")?,
    })
}

impl Account {
    pub(super) fn apply_room_todo(
        &mut self,
        actor: &RoomActor,
        cmd: &BotGroupTodoCommand,
    ) -> Result<Vec<BotGroupTodo>> {
        let room_id = normalize_room_id(&cmd.room_id)?;
        let action = cmd.action.trim();
        if !matches!(action, "list" | "add" | "check" | "remove" | "clear") {
            return Err("unsupported todo action".into());
        }
        let room = self
            .rooms
            .get(&room_id)
            .filter(|r| !r.archived)
            .ok_or("unknown room")?;
        if !actor.is_user() && !actor.is_main() && !actor.is_room_member(room) {
            return Err("Only members of this group or a Main Bot can manage group todos.".into());
        }
        if action == "list" {
            return Ok(room.todos.clone().unwrap_or_default());
        }

        // Validate inputs completely before mutating state (fail-closed zero mutation).
        let mut todos = room.todos.clone().unwrap_or_default();
        match action {
            "add" => {
                if todos.len() >= MAX_ROOM_TODOS {
                    return Err(format!(
                        "Room todo list is full (maximum {MAX_ROOM_TODOS} items). Remove or clear completed todos first."
                    ));
                }
                let raw = cmd.text.as_deref().ok_or("missing todo text")?;
                let text = validate_text(raw, "todo text", MAX_TODO_TEXT, true)?;
                todos.push(BotGroupTodo {
                    id: id(),
                    text,
                    done: false,
                    created_by: actor.actor_id().to_owned(),
                    created_at: now(),
                    done_by: None,
                    done_at: None,
                });
            }
            "check" => {
                let todo_id = cmd
                    .todo_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("missing todo_id")?;
                let item = todos
                    .iter_mut()
                    .find(|t| t.id == todo_id)
                    .ok_or("unknown todo")?;
                let next_done = cmd.done.unwrap_or(!item.done);
                item.done = next_done;
                if next_done {
                    item.done_by = Some(actor.actor_id().to_owned());
                    item.done_at = Some(now());
                } else {
                    item.done_by = None;
                    item.done_at = None;
                }
            }
            "remove" => {
                let todo_id = cmd
                    .todo_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("missing todo_id")?;
                let before = todos.len();
                todos.retain(|t| t.id != todo_id);
                if todos.len() == before {
                    return Err("unknown todo".into());
                }
            }
            "clear" => {
                todos.retain(|t| !t.done);
            }
            _ => return Err("unsupported todo action".into()),
        }

        if let Some(room) = self.rooms.get_mut(&room_id) {
            room.todos = Some(todos.clone());
            room.version += 1;
        }
        self.tick();
        Ok(todos)
    }
}
