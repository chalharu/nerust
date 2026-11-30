//! Shared macOS controller enumeration: snapshot the GameController list
//! and hand the first match to the caller. Both peripheral readers poll
//! this way, so hotplug needs no bookkeeping anywhere and the unsafe
//! snapshot block lives in exactly one place.

use objc2_game_controller::GCController;

pub(crate) fn first_controller<T>(mut pick: impl FnMut(&GCController) -> Option<T>) -> Option<T> {
    // SAFETY: snapshot getter; the retained array outlives this scope and
    // each controller is only read, never stored.
    unsafe {
        let controllers = GCController::controllers();
        for index in 0..controllers.count() {
            let controller = controllers.objectAtIndex(index);
            if let Some(found) = pick(&controller) {
                return Some(found);
            }
        }
        None
    }
}

/// Snapshot controller count for diagnostics: the absent-motion warn
/// names how many pads the framework sees, so "no pads" and "pads
/// without motion" tell apart.
pub(crate) fn controller_count() -> usize {
    // SAFETY: snapshot getter only; the retained array drops at scope end.
    unsafe { GCController::controllers().count() as usize }
}
