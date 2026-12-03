mod audio;
mod capture;
pub(crate) mod catalog;
pub mod dto;
mod editor;
mod gamepad;
mod general;
mod input;
mod notification;
mod projection;
#[cfg(test)]
mod projection_test;
pub mod property;
mod rumble_motion;
mod settings_viewmodel;
mod shortcuts;
pub(crate) mod state;
mod system;
#[cfg(test)]
pub(crate) mod test_factory;
#[cfg(test)]
pub(crate) mod test_support;
mod topology_adapter;
mod validation;
mod video;

pub use editor::SettingsEditor;
pub use property::{ReadOnlyObservableProperty, Subscription};
pub use settings_viewmodel::SettingsViewModel;
#[cfg(test)]
pub use state::NoopStoragePathValidator;
pub use state::{EditorState, StoragePathError, StoragePathValidator, ViewModelError};
pub use validation::{ValidationIssue, ValidationIssueKind, ValidationScope, ValidationState};

pub use audio::AudioSettingsViewModel;
pub use capture::CaptureViewModel;
pub use capture::prompt_for;
pub use gamepad::GamepadViewModel;
pub use general::GeneralSettingsViewModel;
pub use input::InputSettingsViewModel;
pub use notification::NotificationSettingsViewModel;
pub use rumble_motion::RumbleMotionViewModel;
pub use shortcuts::ShortcutsViewModel;
pub use system::SystemSettingsViewModel;
pub use topology_adapter::build_topology;
pub use video::VideoSettingsViewModel;
