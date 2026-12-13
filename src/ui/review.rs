//! The queue panel keeps suggestions attached to their song. Filtered row
//! indices are local to the window and never sent to the desktop controller.
use super::*;

impl WindowState {
    pub(super) fn update_recordings(&self, items: Rc<Vec<RecordingRow>>) {
        let selected = self.selected_recording();
        let pending = items.iter().filter(|row| row.video.is_none()).count();
        self.recording_count.set(pending);
        if items.is_empty() {
            self.reviewing.set(false);
        }
        if pending == items.len() || pending == 0 {
            self.recorded.set(!items.is_empty() && pending == 0);
        }
        self.recording_items.replace(items);
        self.filter_recordings(selected);
    }

    pub(super) fn recording_index(&self, row: usize) -> Option<usize> {
        self.review_indices.borrow().get(row).copied()
    }

    pub(super) fn selected_recording(&self) -> Option<RecordingRow> {
        let index = self.recording_index(self.selected(Id::Recordings)?)?;
        self.recording_items.borrow().get(index).cloned()
    }

    pub(super) fn filter_recordings(&self, selected: Option<RecordingRow>) {
        let query = crate::desktop::fold(&get_text(self[Id::ReviewSearch]));
        let items = self.recording_items.borrow().clone();
        let indices: Vec<_> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                if item.video.is_some() != self.recorded.get() {
                    return false;
                }
                if query.is_empty() {
                    return true;
                }
                let label = crate::desktop::fold(&item.label);
                query.split_whitespace().all(|word| label.contains(word))
            })
            .map(|(index, _)| index)
            .collect();
        let restore = selected.as_ref().and_then(|old| {
            indices.iter().position(|&index| {
                let item = &items[index];
                old.track == item.track
                    && old.public == item.public
                    && old.video.is_some() == item.video.is_some()
            })
        });
        let count = indices.len();
        self.review_indices.replace(indices);
        let list = self[Id::Recordings];
        let draft = get_text(self[Id::Video]);
        let mut state: LVITEMW = unsafe { std::mem::zeroed() };
        state.stateMask = LVIS_SELECTED | LVIS_FOCUSED;
        unsafe {
            SendMessageW(
                list,
                LVM_SETITEMSTATE,
                usize::MAX,
                &state as *const _ as isize,
            )
        };
        self.set_row_count(Id::Recordings, count);
        if let Some(row) = restore {
            state.state = state.stateMask;
            unsafe { SendMessageW(list, LVM_SETITEMSTATE, row, &state as *const _ as isize) };
            self.recording_selection_changed();
            if selected
                .as_ref()
                .is_some_and(|old| old.video == items[self.review_indices.borrow()[row]].video)
            {
                set_text(self[Id::Video], &draft);
            }
        } else {
            set_text(self[Id::Video], "");
            set_text(
                self[Id::RecordingFeedback],
                if count == 0 {
                    "No matching songs."
                } else if self.recorded.get() {
                    "Select a song to edit its YouTube link."
                } else {
                    "Select a song, then choose or paste a video."
                },
            );
            if count > 0 {
                self.focus_row(Id::Recordings, 0);
                unsafe { SendMessageW(list, LVM_ENSUREVISIBLE, 0, 0) };
            }
        }
        unsafe { InvalidateRect(list, null(), 0) };
    }

    pub(super) fn recording_selection_changed(&self) {
        let song = self.selected_recording();
        if let Some(video) = song.as_ref().and_then(|song| song.video.as_ref()) {
            set_text(
                self[Id::Video],
                &format!("https://www.youtube.com/watch?v={}", video.0),
            );
            set_text(
                self[Id::RecordingFeedback],
                "Replace the YouTube link and save.",
            );
        } else {
            set_text(self[Id::Video], "");
            set_text(
                self[Id::RecordingFeedback],
                if self.recorded.get() {
                    "Select a song to edit its YouTube link."
                } else {
                    "Choose a suggestion or paste a link."
                },
            );
        }
    }

    fn song_to_edit(&self) -> Option<RecordingRow> {
        let song = self.selected_recording();
        if song.is_none() {
            set_text(self[Id::RecordingFeedback], "Select a song first.");
        }
        song
    }

    pub(super) fn suggest_recording(&self) {
        let Some(song) = self.song_to_edit().filter(|song| song.video.is_none()) else {
            return;
        };
        if song.candidates.is_empty() {
            set_text(
                self[Id::RecordingFeedback],
                "No suggestions. Paste a YouTube link.",
            );
            return;
        }
        let choice = unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            for (i, candidate) in song.candidates.iter().enumerate() {
                let mut label = candidate.title.clone();
                let artist = if candidate.artists.is_empty() {
                    candidate.channel.clone().unwrap_or_default()
                } else {
                    candidate.artists.join(", ")
                };
                if !artist.is_empty() {
                    label.push_str(&format!(" · {artist}"));
                }
                if let Some(ms) = candidate.duration_ms {
                    label.push_str(&format!(" · {}:{:02}", ms / 60000, ms / 1000 % 60));
                }
                label.push_str(&format!(" · {}", candidate.video_id.0));
                AppendMenuW(
                    menu,
                    MF_STRING,
                    i + 1,
                    wide(&label.replace('&', "&&")).as_ptr(),
                );
            }
            let mut rect = std::mem::zeroed();
            GetWindowRect(self[Id::Suggestions], &mut rect);
            let choice = TrackPopupMenu(
                menu,
                TPM_NONOTIFY | TPM_RETURNCMD | TPM_BOTTOMALIGN,
                rect.left,
                rect.top,
                0,
                self.window,
                null(),
            );
            DestroyMenu(menu);
            choice
        };
        if choice > 0 {
            self.choose_candidate(&song, choice as usize - 1);
        }
    }

    pub(super) fn choose_candidate(&self, song: &RecordingRow, index: usize) {
        // A popup runs a nested message loop, during which the list may change.
        if self.selected_recording().as_ref() == Some(song) {
            if let Some(candidate) = song.candidates.get(index) {
                set_text(self[Id::Video], &candidate.video_id.0);
                set_text(self[Id::RecordingFeedback], &candidate.title);
            }
        }
    }

    pub(super) fn confirm_recording(&self) -> Option<UiAction> {
        let song = self.song_to_edit()?;
        let Ok(video) = parse_video(&get_text(self[Id::Video])) else {
            set_text(
                self[Id::RecordingFeedback],
                if song.video.is_some() {
                    "Enter a valid YouTube link or video ID."
                } else {
                    "Choose a suggestion or check the link."
                },
            );
            return None;
        };
        set_text(self[Id::RecordingFeedback], "");
        if song.video.is_none() {
            set_text(self[Id::Video], "");
        }
        Some(UiAction::ConfirmRecording(song.track, song.public, video))
    }
}
