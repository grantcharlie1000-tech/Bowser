//! Validate the shared notes and tasks wire. File pickers and storage belong to the host.
use crate::{
    chrome_host::protocol::{self, PanelFields},
    notes_book::{self, Book, FileKind, Scope},
    productivity::Task,
};
pub(crate) fn snapshot(book: &Book, tasks: &[Task]) -> Option<String> {
    protocol::snap_json("notes", |out| {
        out.string("sort", book.sort.key());
        out.array("folders", |items| {
            for folder in &book.folders {
                items.object(|item| {
                    item.uint("id", folder.id);
                    item.string("name", &folder.name);
                });
            }
        });
        out.array("notes", |items| {
            for note in book.ordered(book.sort) {
                let meta = book.meta_of(note.id);
                items.object(|item| {
                    item.uint("id", note.id);
                    item.string("title", &note.title);
                    item.string("body", &note.body);
                    item.string("addr", &meta.addr);
                    item.uint("created", meta.created);
                    item.uint("folder", meta.folder);
                });
            }
        });
        out.array("tasks", |items| {
            for task in tasks {
                items.object(|item| {
                    item.uint("id", task.id);
                    item.string("text", &task.text);
                    item.bool("complete", task.complete);
                });
            }
        });
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Edit {
    Book,
    Tasks,
    Import,
    Export(Scope, FileKind),
    Ignore,
}

pub(crate) fn edit(
    book: &mut Book,
    tasks: &mut Vec<Task>,
    f: PanelFields,
    now: (u64, u64),
) -> Result<Edit, String> {
    let (seconds, micros) = now;
    let id = f.id.unwrap_or_default();
    let text = f.text.as_deref().unwrap_or_default();
    let fields =
        |has_id: bool, has_text: bool| f.id.is_some() == has_id && f.text.is_some() == has_text;
    let plain = f.parent.is_none()
        && f.before.is_none()
        && f.on.is_none()
        && f.n.is_none()
        && f.url.is_none();
    let empty = plain && fields(false, false);
    let named = plain && fields(true, true);
    let id_only = plain && fields(true, false);
    let err = |e: notes_book::Refused| e.to_string();
    match f.a.as_str() {
        "add-note" if empty => {
            book.add("New note", "", "", 0, seconds, micros)
                .map_err(err)?;
        }
        "save-title" if named && text.chars().count() <= 2048 => {
            let Some(note) = book.notes.iter_mut().find(|n| n.id == id) else {
                return Ok(Edit::Ignore);
            };
            let title = notes_book::plain_line(text, notes_book::MAX_TITLE_CHARS);
            note.title = if title.is_empty() {
                "Untitled note".into()
            } else {
                title
            }
        }
        "save-body" if named && text.chars().count() <= notes_book::MAX_BODY_CHARS => {
            let Some(note) = book.notes.iter_mut().find(|n| n.id == id) else {
                return Ok(Edit::Ignore);
            };
            note.body = text.to_owned();
        }
        "delete-note" if id_only => {
            book.delete_note(id);
        }
        "sort" if plain && fields(false, true) => {
            let Some(sort) = notes_book::Sort::parse(text) else {
                return Ok(Edit::Ignore);
            };
            book.sort = sort
        }
        "move-note"
            if fields(true, false)
                && f.parent.is_none()
                && f.on.is_none()
                && f.url.is_none()
                && f.n.is_none() =>
        {
            book.move_note(id, f.before).map_err(err)?
        }
        "note-folder"
            if fields(true, false)
                && f.parent.is_some()
                && f.before.is_none()
                && f.on.is_none()
                && f.url.is_none()
                && f.n.is_none() =>
        {
            book.set_folder(id, f.parent.unwrap_or_default())
                .map_err(err)?
        }
        "folder-add" if plain && fields(false, true) && text.chars().count() <= 120 => {
            book.add_folder(text, micros).map_err(err)?;
        }
        "folder-rename" if named && text.chars().count() <= 120 => {
            book.rename_folder(id, text).map_err(err)?
        }
        "folder-delete" if id_only => book.delete_folder(id).map_err(err)?,
        "export"
            if f.parent.is_none() && f.on.is_none() && f.before.is_none() && f.url.is_none() =>
        {
            let kind = match text {
                "md" => FileKind::Markdown,
                "txt" => FileKind::Text,
                _ => return Ok(Edit::Ignore),
            };
            let scope = match f.n {
                Some(0) => Scope::All,
                Some(1) => Scope::Folder(id),
                Some(2) => Scope::One(id),
                _ => return Ok(Edit::Ignore),
            };
            return Ok(Edit::Export(scope, kind));
        }
        "import" if empty => return Ok(Edit::Import),
        "add-task" if empty => {
            let id = tasks
                .iter()
                .map(|t| t.id)
                .max()
                .unwrap_or_default()
                .saturating_add(1)
                .max(micros);
            tasks.push(Task {
                id,
                complete: false,
                text: "New task".into(),
            });
            return Ok(Edit::Tasks);
        }
        "save-task" if named && text.chars().count() <= 2048 => {
            let Some(task) = tasks.iter_mut().find(|t| t.id == id) else {
                return Ok(Edit::Ignore);
            };
            task.text = text.to_owned();
            return Ok(Edit::Tasks);
        }
        "delete-task" if id_only => {
            tasks.retain(|t| t.id != id);
            return Ok(Edit::Tasks);
        }
        "toggle-task"
            if fields(true, false)
                && f.on.is_some()
                && f.before.is_none()
                && f.parent.is_none()
                && f.n.is_none()
                && f.url.is_none() =>
        {
            let Some(task) = tasks.iter_mut().find(|t| t.id == id) else {
                return Ok(Edit::Ignore);
            };
            task.complete = f.on.unwrap_or_default();
            return Ok(Edit::Tasks);
        }
        _ => return Ok(Edit::Ignore),
    }
    Ok(Edit::Book)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn edits_route_to_the_right_file_and_extra_fields_are_rejected() {
        let mut b = Book::default();
        let mut t = vec![];
        let field = |a: &str| PanelFields {
            a: a.to_owned(),
            ..Default::default()
        };
        let mut apply = |f| edit(&mut b, &mut t, f, (123, 123456)).unwrap();
        assert_eq!(apply(field("add-note")), Edit::Book);
        assert_eq!(apply(field("add-task")), Edit::Tasks);
        assert_eq!(
            apply(PanelFields {
                id: Some(123456),
                text: Some("hello".into()),
                ..field("save-body")
            }),
            Edit::Book
        );
        assert_eq!(
            apply(PanelFields {
                id: Some(123456),
                on: Some(true),
                ..field("toggle-task")
            }),
            Edit::Tasks
        );
        assert_eq!(
            apply(PanelFields {
                id: Some(123456),
                before: Some(3),
                ..field("delete-note")
            }),
            Edit::Ignore
        );
        assert_eq!(b.notes[0].body, "hello");
        assert!(t[0].complete);
    }
}
