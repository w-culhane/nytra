//! Updating the lists the UI already shows without rebuilding their rows.
//!
//! A row Slint builds anew starts with no hover, and only learns the pointer
//! is over it when the pointer next moves. So a click whose effect rebuilt the
//! list (adding a track to the queue, removing one from it, a favourite)
//! dropped the hover highlight, and the buttons only drawn while hovered, from
//! under a still pointer. These helpers keep each row's instance and change
//! its data instead.

use slint::{Model, ModelNotify, ModelRc, VecModel};

/// `rows` as the contents of `current`: changed rows are set in place and the
/// tail grown or cut, when `current` is a `VecModel`. Otherwise (an empty
/// default model, say) a new model holds them. Returns the model to show,
/// which is `current` itself when it was updated.
pub fn sync<T: Clone + PartialEq + 'static>(current: ModelRc<T>, rows: Vec<T>) -> ModelRc<T> {
    let Some(model) = current.as_any().downcast_ref::<VecModel<T>>() else {
        return ModelRc::new(VecModel::from(rows));
    };
    let new_len = rows.len();
    let mut rows = rows.into_iter();
    for (i, row) in rows.by_ref().take(model.row_count()).enumerate() {
        if model.row_data(i).as_ref() != Some(&row) {
            model.set_row_data(i, row);
        }
    }
    model.extend(rows);
    while model.row_count() > new_len {
        model.remove(model.row_count() - 1);
    }
    current
}

/// Tell the views of a custom model that its rows went from `old` to `new` in
/// number and may each have changed, without the reset that would rebuild
/// them all.
pub fn notify_replaced(notify: &ModelNotify, old: usize, new: usize) {
    for row in 0..old.min(new) {
        notify.row_changed(row);
    }
    if new > old {
        notify.row_added(old, new - old);
    } else if old > new {
        notify.row_removed(new, old - new);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(model: &ModelRc<i32>) -> Vec<i32> {
        model.iter().collect()
    }

    #[test]
    fn sync_updates_a_vec_model_in_place() {
        let shown = ModelRc::new(VecModel::from(vec![1, 2, 3]));
        let kept = sync(shown.clone(), vec![1, 5, 3, 4]);
        assert_eq!(kept, shown);
        assert_eq!(rows(&shown), [1, 5, 3, 4]);

        sync(shown.clone(), vec![7]);
        assert_eq!(rows(&shown), [7]);
    }

    #[test]
    fn sync_makes_a_model_when_none_is_shown() {
        let shown = sync(ModelRc::default(), vec![1, 2]);
        assert_eq!(rows(&shown), [1, 2]);
    }
}
