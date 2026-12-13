//! The rows of the lists: their drawing, icons, hover and keys.

use windows_sys::Win32::{
    Graphics::Gdi::{
        ClientToScreen, RectVisible, ScreenToClient, COLOR_GRAYTEXT, COLOR_HIGHLIGHT,
        COLOR_HIGHLIGHTTEXT,
    },
    UI::Input::KeyboardAndMouse::{
        GetKeyState, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_C, VK_CONTROL, VK_DELETE,
        VK_DOWN, VK_ESCAPE, VK_F5, VK_H, VK_RETURN, VK_SPACE, VK_UP,
    },
};

use super::{paint::Icon, theme::Color, *};

/// The list row under the pointer.
#[derive(Clone, Copy)]
pub(super) struct Hover {
    list: Id,
    point: POINT,
    row: usize,
    icon: Option<Icon>,
}

// Beside the timers of `controls`.
pub(super) const SPIN_TIMER: usize = 0x5903;
pub(super) const SPIN_FRAME_MS: u32 = 40;
/// One turn of the circle on a playlist that is being read.
const SPIN_MS: u128 = 1_000;
const COPYABLE_LISTS: [Id; 4] = [Id::Tracks, Id::Queue, Id::Recordings, Id::Unavailable];

/// An icon at the right end of a row; without an action it is drawn disabled.
struct RowIcon {
    icon: Icon,
    area: RECT,
    action: Option<UiAction>,
}

/// The parts of a row and where they go.
struct Content {
    /// The number, or the mark of a playlist.
    lead: RECT,
    number: String,
    title: String,
    title_area: RECT,
    /// Plays or the track count.
    meta: String,
    meta_area: RECT,
    /// The equaliser of the playing row, or the dot of a failed import.
    sign: Option<RECT>,
    icons: Vec<RowIcon>,
    hovered: bool,
    focused: bool,
    selected: bool,
}

fn count_text(count: usize) -> String {
    match (count / 1000, count / 100 % 10) {
        (0, _) => count.to_string(),
        (thousands, 0) => format!("{thousands}k"),
        (thousands, tenths) => format!("{thousands}.{tenths}k"),
    }
}

fn plays_text(listens: Option<u64>) -> String {
    match listens {
        None => String::new(),
        Some(0) => "new".into(),
        Some(1) => "1 play".into(),
        Some(listens) => format!("{listens} plays"),
    }
}

fn row_rect(list: HWND, row: usize) -> Option<RECT> {
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    rect.left = LVIR_BOUNDS as i32;
    let found = unsafe { SendMessageW(list, LVM_GETITEMRECT, row, &mut rect as *mut _ as isize) };
    (found != 0).then_some(rect)
}

fn row_at(list: HWND, point: POINT) -> Option<usize> {
    let mut hit: LVHITTESTINFO = unsafe { std::mem::zeroed() };
    hit.pt = point;
    unsafe { SendMessageW(list, LVM_SUBITEMHITTEST, 0, &mut hit as *mut _ as isize) };
    usize::try_from(hit.iItem).ok()
}

/// Call before the client area can shrink: a column wider than it brings up a horizontal scroll
/// bar. `fit_column` must follow.
fn narrow_column(list: HWND) {
    unsafe { SendMessageW(list, LVM_SETCOLUMNWIDTH, 0, 1) };
}

/// Makes rows as wide as the list, with or without a vertical scroll bar.
fn fit_column(list: HWND) {
    let mut client: RECT = unsafe { std::mem::zeroed() };
    unsafe {
        GetClientRect(list, &mut client);
        SendMessageW(list, LVM_SETCOLUMNWIDTH, 0, client.right as isize);
    }
}

/// Copies as much of `text` as fits, with a final zero.
pub(super) unsafe fn copy_text(text: &str, output: *mut u16, capacity: i32) {
    if output.is_null() || capacity <= 0 {
        return;
    }
    let output = unsafe { std::slice::from_raw_parts_mut(output, capacity as usize) };
    let mut len = 0;
    for character in text.chars() {
        if character == '\0' || len + character.len_utf16() >= output.len() {
            break;
        }
        len += character.encode_utf16(&mut output[len..]).len();
    }
    output[len] = 0;
}

impl WindowState {
    fn playlist_line(&self, row: usize) -> (usize, bool) {
        self.playlist_lines
            .borrow()
            .get(row)
            .copied()
            .unwrap_or((row, false))
    }

    fn label(&self, id: Id, row: usize) -> String {
        let row = if id == Id::Playlists {
            self.playlist_line(row).0
        } else {
            row
        };
        if id == Id::Recordings {
            return self
                .recording_index(row)
                .and_then(|index| {
                    self.recording_items
                        .borrow()
                        .get(index)
                        .map(|item| item.label.clone())
                })
                .unwrap_or_default();
        }
        if id == Id::SavedPlaylists {
            return self
                .saved_playlists
                .borrow()
                .get(row)
                .map(|link| match &link.details {
                    Some((name, 1)) => format!("{name} (1 track)"),
                    Some((name, n)) => format!("{name} ({n} tracks)"),
                    None => link.id.provider_link(),
                })
                .unwrap_or_default();
        }
        let index = LISTS.iter().position(|list| *list == id);
        let rows = index.map(|index| self.rows.borrow()[index].clone());
        rows.and_then(|rows| rows.get(row)).unwrap_or_default()
    }

    /// Details of a row of the track list or the queue.
    fn track(&self, id: Id, row: usize) -> Option<TrackRow> {
        let index = [Id::Tracks, Id::Queue]
            .iter()
            .position(|list| *list == id)?;
        // The borrow ends before the lookup runs.
        let track = Rc::clone(&self.track_rows.borrow()[index]);
        track(row)
    }

    fn track_title(&self, id: Id, row: usize) -> Option<String> {
        match id {
            Id::Recordings => {
                let index = self.recording_index(row)?;
                Some(self.recording_items.borrow().get(index)?.title.clone())
            }
            Id::Unavailable => Some(self.label(id, row)),
            _ => self.track(id, row).map(|track| track.title),
        }
    }

    fn favourite(&self, id: Id, row: usize) -> bool {
        let index = [Id::Tracks, Id::Queue].iter().position(|list| *list == id);
        let heart = index.map(|index| Rc::clone(&self.hearts.borrow()[index]));
        heart.is_some_and(|heart| heart(row))
    }

    /// The icons of a row from left to right, for drawing and for clicks.
    fn icons(&self, id: Id, row: usize, area: RECT) -> Vec<RowIcon> {
        let heart = || match self.favourite(id, row) {
            true => Icon::HeartFilled,
            false => Icon::Heart,
        };
        // The space right of the icons and between them.
        let (margin, gap, icons) = match id {
            Id::Tracks => (
                10,
                12,
                vec![
                    (heart(), Some(UiAction::ToggleFavouriteTrack(row))),
                    (Icon::Add, Some(UiAction::AddOpening(row))),
                ],
            ),
            Id::Queue => (
                4,
                0,
                vec![(heart(), Some(UiAction::ToggleFavouriteQueueRow(row)))],
            ),
            Id::Opening => {
                let up = (row > 0).then_some(UiAction::MoveOpeningUp(row));
                let count = unsafe { SendMessageW(self[id], LVM_GETITEMCOUNT, 0, 0) } as usize;
                let down = (row + 1 < count).then_some(UiAction::MoveOpeningDown(row));
                let remove = Some(UiAction::RemoveOpening(row));
                (
                    10,
                    4,
                    vec![(Icon::Up, up), (Icon::Down, down), (Icon::Remove, remove)],
                )
            }
            Id::Recordings if self.recorded.get() => (
                4,
                0,
                vec![
                    (Icon::Check, None),
                    (Icon::Trash, self.dismiss_action(id, row)),
                ],
            ),
            Id::Recordings | Id::Unavailable => {
                (4, 0, vec![(Icon::Trash, self.dismiss_action(id, row))])
            }
            Id::SavedPlaylists => (
                4,
                0,
                vec![(
                    Icon::Trash,
                    self.saved_playlists
                        .borrow()
                        .get(row)
                        .map(|link| UiAction::ForgetLink(link.id.clone())),
                )],
            ),
            Id::Playlists => {
                let playlists = self.playlist_rows.borrow();
                let (row, detail) = self.playlist_line(row);
                if detail {
                    return Vec::new();
                }
                let playlist = playlists.get(row);
                let icon = match playlist.map(|row| &row.state) {
                    Some(PlaylistState::Queued | PlaylistState::Reading(_)) => {
                        Some((Icon::Cancel, Some(UiAction::CancelImport(row))))
                    }
                    Some(PlaylistState::Failed(_) | PlaylistState::Cancelled)
                        if playlist.is_some_and(|row| row.can_retry) =>
                    {
                        Some((Icon::Retry, Some(UiAction::RetryImport(row))))
                    }
                    _ => None,
                };
                (10, 0, Vec::from_iter(icon))
            }
            _ => (0, 0, Vec::new()),
        };
        let px = |value| scale(value, self.painter.dpi());
        let size = px(28);
        let top = area.top + (area.bottom - area.top - size) / 2;
        let count = icons.len() as i32;
        let place = |(index, (icon, action)): (usize, _)| {
            let right = area.right - px(margin) - (count - 1 - index as i32) * (size + px(gap));
            RowIcon {
                icon,
                area: RECT {
                    left: right - size,
                    top,
                    right,
                    bottom: top + size,
                },
                action,
            }
        };
        icons.into_iter().enumerate().map(place).collect()
    }

    fn dismiss_action(&self, id: Id, row: usize) -> Option<UiAction> {
        match id {
            Id::Unavailable => self
                .unavailable_keys
                .borrow()
                .get(row)
                .cloned()
                .map(UiAction::DismissUnavailable),
            Id::Recordings => {
                let idx = self.recording_index(row)?;
                let items = self.recording_items.borrow();
                let item = items.get(idx)?;
                Some(match &item.video {
                    Some(video) => {
                        UiAction::ForgetRecording(item.track.clone(), item.public, video.clone())
                    }
                    None => UiAction::DismissReview(item.track.clone(), item.public),
                })
            }
            _ => None,
        }
    }

    fn icon_at(&self, id: Id, row: usize, point: POINT) -> Option<RowIcon> {
        let area = row_rect(self[id], row)?;
        let mut icons = self.icons(id, row, area).into_iter();
        icons.find(|icon| unsafe { PtInRect(&icon.area, point) } != 0)
    }

    /// Follows the pointer, and repaints the row it left and the row it entered.
    fn set_hover(&self, id: Id, point: Option<POINT>) {
        let hover = point.and_then(|point| {
            let row = row_at(self[id], point)?;
            let icon = self.icon_at(id, row, point).map(|icon| icon.icon);
            Some(Hover {
                list: id,
                point,
                row,
                icon,
            })
        });
        let previous = self.hover.replace(hover);
        let place = |hover: Hover| (hover.list, hover.row, hover.icon);
        if previous.map(place) == hover.map(place) {
            return;
        }
        for hover in [previous, hover].into_iter().flatten() {
            if let Some(area) = row_rect(self[hover.list], hover.row) {
                unsafe { InvalidateRect(self[hover.list], &area, 0) };
            }
        }
        // A tip keeps the text of the part it opened on.
        unsafe {
            let tips = SendMessageW(self[id], LVM_GETTOOLTIPS, 0, 0) as HWND;
            SendMessageW(tips, TTM_POP, 0, 0);
        }
    }

    /// Finds what is now under a pointer that did not move.
    pub(super) fn refresh_hover(&self) {
        if let Some(hover) = self.hover.get() {
            self.set_hover(hover.list, Some(hover.point));
        }
    }

    fn click(&self, id: Id, point: POINT, double: bool) {
        let Some(row) = row_at(self[id], point) else {
            return;
        };
        let action = match self.icon_at(id, row, point) {
            // The first click on Retry may have put Cancel in its place.
            Some(_)
                if double
                    && matches!(
                        id,
                        Id::Playlists | Id::SavedPlaylists | Id::Recordings | Id::Unavailable
                    ) =>
            {
                None
            }
            Some(icon) => icon.action,
            None => match id {
                Id::SavedPlaylists if !double => {
                    self.choose_saved_link(row);
                    None
                }
                Id::Playlists => Some(UiAction::TogglePlaylist(self.playlist_line(row).0)),
                // The first click already plays the row.
                Id::Queue if !double => Some(UiAction::PlayQueueRow(row)),
                _ => None,
            },
        };
        if let Some(action) = action {
            self.send_row_action(action);
        }
    }

    fn send_row_action(&self, action: UiAction) {
        let action = match action {
            // These also move the selection along.
            UiAction::MoveOpeningUp(row) => self.move_opening(row, -1),
            UiAction::MoveOpeningDown(row) => self.move_opening(row, 1),
            action => Some(action),
        };
        if let Some(action) = action {
            (self.send)(action);
        }
    }

    /// What a key does on the focused row.
    fn key_action(&self, id: Id, key: u16, alt: bool) -> Option<UiAction> {
        let row = self.focused_row(id)?;
        let row = if id == Id::Playlists {
            self.playlist_line(row).0
        } else {
            row
        };
        Some(match (id, key, alt) {
            (Id::Unavailable | Id::Recordings, VK_DELETE, false) => {
                return self.dismiss_action(id, row)
            }
            (Id::SavedPlaylists, VK_DELETE, false) => {
                UiAction::ForgetLink(self.saved_playlists.borrow().get(row)?.id.clone())
            }
            (Id::Playlists, VK_SPACE | VK_RETURN, false) => UiAction::TogglePlaylist(row),
            (Id::Playlists, VK_DELETE, false) => UiAction::CancelImport(row),
            (Id::Playlists, VK_F5, false) => UiAction::RetryImport(row),
            (Id::Tracks, VK_RETURN, false) => UiAction::AddOpening(row),
            (Id::Tracks, VK_H, false) => UiAction::ToggleFavouriteTrack(row),
            (Id::Opening, VK_UP, true) => UiAction::MoveOpeningUp(row),
            (Id::Opening, VK_DOWN, true) => UiAction::MoveOpeningDown(row),
            (Id::Opening, VK_DELETE, false) => UiAction::RemoveOpening(row),
            (Id::Queue, VK_RETURN, false) => UiAction::PlayQueueRow(row),
            (Id::Queue, VK_H, false) => UiAction::ToggleFavouriteQueueRow(row),
            _ => return None,
        })
    }

    /// Sets the row heights. A list view has no such setting, but makes room for its image list.
    pub(super) fn size_rows(&self) {
        for id in LISTS {
            let height = if id == Id::Playlists { 40 } else { 38 };
            let height = scale(height, self.painter.dpi());
            unsafe {
                // A row is one pixel higher than its image.
                let images = ImageList_Create(1, height - 1, ILC_COLOR, 0, 0);
                let small = LVSIL_SMALL as usize;
                let previous = SendMessageW(self[id], LVM_SETIMAGELIST, small, images);
                // The list frees only the one it still has when it closes.
                ImageList_Destroy(previous);
            }
        }
    }

    pub(super) fn focused_row(&self, id: Id) -> Option<usize> {
        let focused = LVNI_FOCUSED as isize;
        let row = unsafe { SendMessageW(self[id], LVM_GETNEXTITEM, usize::MAX, focused) };
        usize::try_from(row).ok()
    }

    pub(super) fn focus_row(&self, id: Id, row: usize) {
        let mut item: LVITEMW = unsafe { std::mem::zeroed() };
        item.stateMask = LVIS_FOCUSED;
        item.state = LVIS_FOCUSED;
        let item = &item as *const _ as isize;
        unsafe { SendMessageW(self[id], LVM_SETITEMSTATE, row, item) };
    }

    /// Sets the number of rows. When the focused row is gone, a list in use focuses its last row;
    /// another one picks a visible row when the focus comes to it.
    pub(super) fn set_row_count(&self, id: Id, count: usize) {
        let had_row = self.focused_row(id).is_some() && unsafe { GetFocus() } == self[id];
        // A vertical scroll bar may come or go.
        narrow_column(self[id]);
        unsafe { SendMessageW(self[id], LVM_SETITEMCOUNT, count, LVSICF_NOSCROLL as isize) };
        fit_column(self[id]);
        if had_row && self.focused_row(id).is_none() && count > 0 {
            self.focus_row(id, count - 1);
            unsafe { SendMessageW(self[id], LVM_ENSUREVISIBLE, count - 1, 0) };
        }
    }

    /// Answers WM_NOTIFY from a list.
    pub(super) unsafe fn list_notify(&self, lparam: isize) -> isize {
        let header = unsafe { &*(lparam as *const NMHDR) };
        let Some(id) = LISTS.into_iter().find(|id| self[*id] == header.hwndFrom) else {
            return 0;
        };
        // The code tells which structure the list view sent.
        match header.code {
            NM_CUSTOMDRAW => {
                let draw = unsafe { &*(lparam as *const NMCUSTOMDRAW) };
                if draw.dwDrawStage == CDDS_PREPAINT {
                    self.draw_rows(draw.hdc, id);
                    return CDRF_SKIPDEFAULT as isize;
                }
            }
            LVN_ITEMCHANGED if id == Id::Recordings => {
                let item = unsafe { &*(lparam as *const NMLISTVIEW) };
                if (item.uOldState ^ item.uNewState) & LVIS_SELECTED != 0 {
                    self.recording_selection_changed();
                }
            }
            LVN_GETDISPINFOW => {
                let item = unsafe { &(*(lparam as *const NMLVDISPINFOW)).item };
                if item.mask & LVIF_TEXT != 0 {
                    let text = self.row_text(id, item.iItem as usize);
                    unsafe { copy_text(&text, item.pszText, item.cchTextMax) };
                }
            }
            LVN_GETINFOTIPW => {
                let info = unsafe { &*(lparam as *const NMLVGETINFOTIPW) };
                let text = self.row_tip(id, info.iItem as usize);
                unsafe { copy_text(&text, info.pszText, info.cchTextMax) };
            }
            NM_CLICK | NM_DBLCLK => {
                let click = unsafe { &*(lparam as *const NMITEMACTIVATE) };
                self.click(id, click.ptAction, header.code == NM_DBLCLK);
            }
            LVN_ENDSCROLL => self.refresh_hover(),
            _ => {}
        }
        0
    }

    /// What a screen reader says for a row.
    fn row_text(&self, id: Id, row: usize) -> String {
        if id == Id::Playlists {
            let (index, detail) = self.playlist_line(row);
            if detail {
                if let Some(PlaylistState::Failed(message)) = self
                    .playlist_rows
                    .borrow()
                    .get(index)
                    .map(|playlist| &playlist.state)
                {
                    return message.clone();
                }
            }
        }
        let Some(track) = self.track(id, row) else {
            return self.label(id, row);
        };
        let state = match id {
            Id::Queue if self.queue_cursor.get() == Some(row) => {
                if self.playing.get() {
                    "playing".into()
                } else {
                    "current".into()
                }
            }
            Id::Queue => String::new(),
            _ => plays_text(track.listens),
        };
        let heart = if self.favourite(id, row) {
            "favourite"
        } else {
            ""
        };
        let parts = [track.title.as_str(), &state, heart];
        let parts: Vec<_> = parts.into_iter().filter(|part| !part.is_empty()).collect();
        parts.join(", ")
    }

    /// The name of the icon under the pointer, a title that is cut off, or the import status.
    fn row_tip(&self, id: Id, row: usize) -> String {
        let hover = self.hover.get();
        let hover = hover.filter(|hover| hover.list == id && hover.row == row);
        let name = match hover.and_then(|hover| hover.icon) {
            Some(Icon::Heart) => "Add to favourites",
            Some(Icon::HeartFilled) => "Remove from favourites",
            Some(Icon::Add) => "Add to opening tracks",
            Some(Icon::Check) => "Recording confirmed",
            Some(Icon::Trash) if id == Id::Recordings && self.recorded.get() => {
                "Remove saved recording"
            }
            Some(Icon::Trash) if id == Id::Recordings => "Dismiss until the next lookup",
            Some(Icon::Trash) if id == Id::Unavailable => "Dismiss until the next playback attempt",
            Some(Icon::Trash) => "Delete saved link",
            Some(Icon::Remove) => "Remove",
            Some(Icon::Up) => "Move up",
            Some(Icon::Down) => "Move down",
            Some(Icon::Cancel) => "Cancel import",
            Some(Icon::Retry) => "Retry import",
            _ => "",
        };
        if id == Id::Playlists {
            let label = self.label(id, row);
            return match name {
                "" => label,
                name => format!("{name}. {label}"),
            };
        }
        if !name.is_empty() {
            return name.into();
        }
        let Some(area) = row_rect(self[id], row) else {
            return String::new();
        };
        let content = self.content(id, row, area);
        let space = content.title_area.right - content.title_area.left;
        if self.painter.width(&content.title, Type::Body) > space {
            content.title
        } else {
            String::new()
        }
    }

    fn content(&self, id: Id, row: usize, area: RECT) -> Content {
        let list = self[id];
        let mask = (LVIS_SELECTED | LVIS_FOCUSED) as isize;
        let state = unsafe { SendMessageW(list, LVM_GETITEMSTATE, row, mask) } as u32;
        let focused = state & LVIS_FOCUSED != 0 && unsafe { GetFocus() } == list;
        let hover = self.hover.get();
        let hovered = hover.is_some_and(|hover| hover.list == id && hover.row == row);

        let mut icons = self.icons(id, row, area);
        if id == Id::Opening && !hovered && !focused {
            icons.clear();
        }
        let track = self.track(id, row);
        let mut number = track.as_ref().map(|track| track.number);
        let (mut title, mut meta, mut sign_size) = (String::new(), String::new(), 0);
        match id {
            Id::SavedPlaylists => {
                if let Some(link) = self.saved_playlists.borrow().get(row) {
                    match &link.details {
                        Some((name, count)) => {
                            title = name.clone();
                            meta = if *count == 1 {
                                "1 track".into()
                            } else {
                                format!("{count} tracks")
                            };
                        }
                        None => title = link.id.provider_link(),
                    }
                }
            }
            Id::Playlists => {
                if let Some(playlist) = self.playlist_rows.borrow().get(self.playlist_line(row).0) {
                    title = playlist.name.clone();
                    let read = match playlist.state {
                        PlaylistState::Reading(read) => Some(read),
                        _ => playlist.count,
                    };
                    meta = read.map(count_text).unwrap_or_default();
                    if matches!(playlist.state, PlaylistState::Failed(_)) {
                        sign_size = 6;
                    }
                }
            }
            Id::Queue if self.queue_cursor.get() == Some(row) => sign_size = 14,
            Id::Tracks => {
                meta = plays_text(track.as_ref().and_then(|track| track.listens));
            }
            Id::Opening => number = Some(row + 1),
            _ => {}
        }
        if !matches!(id, Id::Playlists | Id::SavedPlaylists) {
            title = track.map_or_else(|| self.label(id, row), |track| track.title);
        }
        let number = number.map(|number| number.to_string()).unwrap_or_default();

        let px = |value| scale(value, self.painter.dpi());
        let (lead, gap, icon_gap) = match id {
            Id::Playlists => (18, 10, 4),
            Id::Queue => (24, 10, 4),
            Id::SavedPlaylists => (0, 4, 4),
            Id::Unavailable | Id::Recordings => (0, 0, 4),
            _ => (28, 12, 12),
        };
        let span = |left: i32, right: i32| RECT {
            left,
            right: right.max(left),
            ..area
        };
        let left = area.left + px(10);
        // Numbers of five digits and more push the title to the right.
        let lead = span(
            left,
            left + px(lead).max(self.painter.width(&number, Type::Meta)),
        );
        let mut right = match icons.first() {
            Some(icon) => icon.area.left - px(icon_gap),
            None => area.right - px(10),
        };
        let sign = (sign_size > 0).then(|| {
            let size = px(sign_size);
            let top = area.top + (area.bottom - area.top - size) / 2;
            let sign = RECT {
                left: right - size,
                top,
                right,
                bottom: top + size,
            };
            right = sign.left - px(gap);
            sign
        });
        let meta_area = span(right - self.painter.width(&meta, Type::Meta), right);
        if !meta.is_empty() {
            right = meta_area.left - px(gap);
        }
        Content {
            lead,
            number,
            title,
            title_area: span(lead.right + px(gap), right),
            meta,
            meta_area,
            sign,
            icons,
            hovered,
            focused,
            selected: state & LVIS_SELECTED != 0,
        }
    }

    fn reading(&self, row: usize) -> bool {
        let playlists = self.playlist_rows.borrow();
        let state = playlists.get(row).map(|playlist| &playlist.state);
        matches!(state, Some(PlaylistState::Reading(_)))
    }

    pub(super) fn draw_spinner(&self, circle: RECT, width: f32, track: Color, arc: Color) {
        let part = if self.settings.get().animations {
            (self.opened.elapsed().as_millis() % SPIN_MS) as f32 / SPIN_MS as f32
        } else {
            0.0
        };
        self.painter.ring(
            circle,
            (circle.right - circle.left) as f32 / 2.0,
            width,
            track.faded(0.35),
        );
        self.painter.arc(circle, width, part, arc);
    }

    /// Keeps the circle turning while a playlist is read, and redraws only its place.
    pub(super) fn spin(&self) {
        let list = self[Id::Playlists];
        let count = self.playlist_lines.borrow().len();
        let mut turning = false;
        for row in (0..count).filter(|row| self.reading(self.playlist_line(*row).0)) {
            turning = self.settings.get().animations;
            if let Some(area) = row_rect(list, row) {
                let mark = self.content(Id::Playlists, row, area).lead;
                unsafe { InvalidateRect(list, &mark, 0) };
            }
        }
        unsafe {
            if turning {
                SetTimer(list, SPIN_TIMER, SPIN_FRAME_MS, None);
            } else {
                KillTimer(list, SPIN_TIMER);
            }
        }
    }

    /// Draws the visible rows in one pass, which costs far less than one pass per row. The list
    /// view draws nothing itself, so the column lines of its theme are gone too.
    fn draw_rows(&self, hdc: HDC, id: Id) {
        let list = self[id];
        let send = |message| unsafe { SendMessageW(list, message, 0, 0) }.max(0) as usize;
        let first = send(LVM_GETTOPINDEX);
        // The last visible row may be cut off.
        let end = send(LVM_GETITEMCOUNT).min(first + send(LVM_GETCOUNTPERPAGE) + 1);
        let rows: Vec<_> = (first..end)
            .filter_map(|row| Some((row, row_rect(list, row)?)))
            .filter(|(_, area)| unsafe { RectVisible(hdc, area) } != 0)
            .map(|(row, area)| (row, area, self.content(id, row, area)))
            .collect();
        let mut client: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(list, &mut client) };
        let painter = &self.painter;
        painter.paint(list, Some(hdc), POINT { x: 0, y: 0 }, || {
            painter.fill(client, 0.0, painter.palette().card_control);
            for (row, area, content) in &rows {
                self.draw_row(id, *row, *area, content);
            }
        });
    }

    fn draw_row(&self, id: Id, row: usize, area: RECT, content: &Content) {
        let playlists = Rc::clone(&self.playlist_rows.borrow());
        let playlist = (id == Id::Playlists)
            .then(|| self.playlist_line(row))
            .and_then(|(index, detail)| playlists.get(index).map(|item| (item, detail)));
        let cursor = self.queue_cursor.get().filter(|_| id == Id::Queue);
        let playing = cursor == Some(row);
        // In the queue the strong fill marks only the playing row.
        let strong = playing || content.selected && id != Id::Queue;
        let faint = content.hovered || content.selected;

        let painter = &self.painter;
        let palette = painter.palette();
        let high_contrast = self.settings.get().high_contrast;
        let ink = |color: Color| match (high_contrast, strong) {
            (false, _) => color,
            (true, true) => Color::system(COLOR_HIGHLIGHTTEXT),
            (true, false) => palette.text,
        };
        let (text, secondary) = (ink(palette.text), ink(palette.text_secondary));
        let accent = ink(theme::ACCENT);
        let px = |value| scale(value, painter.dpi());
        let radius = px(if id == Id::Playlists { 10 } else { 8 }) as f32;
        let highlight = |area, radius| match high_contrast {
            true => painter.outline(area, radius, text),
            false => painter.fill(area, radius, theme::GLASS_HOVER),
        };
        let middle = (area.top + area.bottom) / 2;
        if strong {
            let fill = match high_contrast {
                true => Color::system(COLOR_HIGHLIGHT),
                false => theme::GLASS_SELECTED,
            };
            painter.fill(area, radius, fill);
        } else if faint {
            highlight(area, radius);
        }
        if content.focused {
            painter.outline(area, radius, ink(theme::ACCENT_STRONG));
        }
        if playing {
            let bar = RECT {
                right: area.left + px(3),
                top: area.top + px(6),
                bottom: area.bottom - px(6),
                ..area
            };
            painter.fill(bar, px(3) as f32 / 2.0, accent);
        }

        if let Some((playlist, detail)) = playlist {
            if detail {
                if let PlaylistState::Failed(reason) = &playlist.state {
                    let bounds = RECT {
                        left: area.left + px(10),
                        right: area.right - px(6),
                        ..area
                    };
                    painter.text(reason, bounds, Type::Status, ink(theme::DANGER));
                }
                return;
            }
            let reading = matches!(playlist.state, PlaylistState::Reading(_));
            let centred = |size: i32| {
                let left = (content.lead.left + content.lead.right - size) / 2;
                RECT {
                    left,
                    top: middle - size / 2,
                    right: left + size,
                    bottom: middle - size / 2 + size,
                }
            };
            // Smaller inside the circle.
            let size = px(if reading { 6 } else { 10 });
            let dot = centred(size);
            let round = size as f32 / 2.0;
            match (playlist.favourites, playlist.selected) {
                (true, true) => painter.icon(Icon::HeartFilled, content.lead, 13, accent),
                (true, false) => painter.icon(Icon::Heart, content.lead, 13, secondary),
                (false, true) => painter.fill(dot, round, accent),
                (false, false) => painter.outline(dot, round, secondary),
            }
            if reading {
                self.draw_spinner(centred(px(16)), px(2) as f32, secondary, accent);
                let line = RECT {
                    left: area.left + px(10),
                    top: area.bottom - px(2),
                    right: area.right - px(10),
                    bottom: area.bottom,
                };
                painter.fill(line, 0.0, accent);
            }
        }
        let number = if playing {
            ink(theme::ACCENT_STRONG)
        } else {
            secondary
        };
        painter.text(&content.number, content.lead, Type::Meta, number);
        let played = cursor.is_some_and(|cursor| row < cursor);
        let title = if played || id == Id::Unavailable {
            secondary
        } else {
            text
        };
        painter.text(&content.title, content.title_area, Type::Body, title);
        painter.text(&content.meta, content.meta_area, Type::Meta, secondary);

        if let Some(sign) = content.sign {
            if playing {
                for (x, y) in [(1, 5), (6, 1), (11, 7)] {
                    let bar = RECT {
                        left: sign.left + px(x),
                        top: sign.top + px(y),
                        right: sign.left + px(x) + px(2),
                        bottom: sign.top + px(13),
                    };
                    painter.fill(bar, px(1) as f32, accent);
                }
            } else {
                let round = (sign.right - sign.left) as f32 / 2.0;
                painter.fill(sign, round, ink(theme::DANGER));
            }
        }
        for icon in &content.icons {
            let hover = self.hover.get().filter(|_| content.hovered);
            let hovered = hover.is_some_and(|hover| hover.icon == Some(icon.icon));
            if hovered && icon.action.is_some() {
                highlight(icon.area, px(8) as f32);
            }
            let color = match icon.icon {
                Icon::Check => accent,
                _ if icon.action.is_none() && high_contrast => Color::system(COLOR_GRAYTEXT),
                _ if icon.action.is_none() => theme::TEXT_DISABLED,
                Icon::HeartFilled => accent,
                _ if hovered => text,
                _ => secondary,
            };
            let size = if icon.icon == Icon::Check { 18 } else { 15 };
            painter.icon(icon.icon, icon.area, size, color);
        }
    }
}

/// Adds hover, keys and the column width to a list view.
pub(super) unsafe extern "system" fn list_proc(
    list: HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    id: usize,
    state: usize,
) -> isize {
    let state = unsafe { &*(state as *const WindowState) };
    let default = || unsafe { DefSubclassProc(list, message, wparam, lparam) };
    let Some(id) = LISTS.into_iter().find(|list| *list as usize == id) else {
        return default();
    };
    match message {
        WM_TIMER if wparam == SPIN_TIMER => {
            state.spin();
            return 0;
        }
        WM_MOUSEMOVE => {
            if state.hover.get().is_none_or(|hover| hover.list != id) {
                let mut leave: TRACKMOUSEEVENT = unsafe { std::mem::zeroed() };
                leave.cbSize = size_of::<TRACKMOUSEEVENT>() as u32;
                leave.dwFlags = TME_LEAVE;
                leave.hwndTrack = list;
                unsafe { TrackMouseEvent(&mut leave) };
            }
            state.set_hover(id, Some(message_point(lparam)));
        }
        // The pointer may already be over another list.
        WM_MOUSELEAVE if state.hover.get().is_some_and(|hover| hover.list == id) => {
            state.set_hover(id, None);
        }
        WM_KEYDOWN if id == Id::SavedPlaylists && wparam == VK_ESCAPE as usize => {
            state.show_saved_panel(false);
            return 0;
        }
        WM_KEYDOWN if id == Id::SavedPlaylists && matches!(wparam as u16, VK_RETURN | VK_SPACE) => {
            if lparam & (1 << 30) == 0 {
                if let Some(row) = state.focused_row(id) {
                    state.choose_saved_link(row);
                }
            }
            return 0;
        }
        WM_CONTEXTMENU if COPYABLE_LISTS.contains(&id) => {
            let target = if lparam == -1 {
                state.focused_row(id).and_then(|row| {
                    let rect = row_rect(list, row)?;
                    let mut point = POINT {
                        x: rect.left,
                        y: rect.bottom,
                    };
                    (unsafe { ClientToScreen(list, &mut point) } != 0).then_some((point, row))
                })
            } else {
                let point = message_point(lparam);
                let mut local = point;
                if unsafe { ScreenToClient(list, &mut local) } != 0 {
                    row_at(list, local).map(|row| (point, row))
                } else {
                    None
                }
            };
            if let Some((point, row)) = target {
                if let Some(title) = state.track_title(id, row) {
                    clipboard::copy_title_menu(state.window, point, &title);
                }
            }
            return 0;
        }
        WM_KEYDOWN
            if COPYABLE_LISTS.contains(&id)
                && wparam == VK_C as usize
                && unsafe { GetKeyState(VK_CONTROL.into()) } < 0 =>
        {
            if lparam & (1 << 30) == 0 {
                if let Some(title) = state
                    .focused_row(id)
                    .and_then(|row| state.track_title(id, row))
                {
                    clipboard::copy_title(state.window, &title);
                }
            }
            return 0;
        }
        WM_KEYDOWN if unsafe { GetKeyState(VK_CONTROL.into()) } >= 0 => {
            if let Some(action) = state.key_action(id, wparam as u16, false) {
                // Holding a key must not toggle or remove again and again.
                if lparam & 1 << 30 == 0 {
                    state.send_row_action(action);
                }
                return 0;
            }
        }
        WM_SYSKEYDOWN => {
            if let Some(action) = state.key_action(id, wparam as u16, true) {
                state.send_row_action(action);
            }
            // Windows must see the key too, or releasing Alt opens the system menu.
        }
        // Finding a title by its first letters would read the whole list.
        WM_CHAR => return 0,
        // Otherwise IsDialogMessage keeps Enter for a default button.
        WM_GETDLGCODE
            if wparam == VK_RETURN as usize
                || (id == Id::SavedPlaylists && wparam == VK_ESCAPE as usize) =>
        {
            return default() | DLGC_WANTMESSAGE as isize;
        }
        // Coming in by Tab, the list view focuses no row.
        WM_SETFOCUS if state.focused_row(id).is_none() => {
            let top = unsafe { SendMessageW(list, LVM_GETTOPINDEX, 0, 0) };
            state.focus_row(id, top.max(0) as usize);
        }
        WM_WINDOWPOSCHANGING => {
            let to = unsafe { &*(lparam as *const WINDOWPOS) };
            let mut from: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetWindowRect(list, &mut from) };
            let size = (from.right - from.left, from.bottom - from.top);
            if to.flags & SWP_NOSIZE == 0 && (to.cx, to.cy) != size {
                narrow_column(list);
            }
        }
        // Showing or hiding a scroll bar also sends this, without a new size. Setting the column
        // then makes the list view scroll twice, past its first row.
        WM_WINDOWPOSCHANGED
            if unsafe { &*(lparam as *const WINDOWPOS) }.flags & SWP_NOSIZE == 0 =>
        {
            let result = default();
            fit_column(list);
            return result;
        }
        _ => {}
    }
    default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use paint::tests::{references, Bitmap};
    use std::sync::mpsc::{channel, Receiver};
    use windows_sys::Win32::Graphics::Gdi::{
        GetSysColor, GetUpdateRect, UpdateWindow, ValidateRect, COLOR_HIGHLIGHT,
        COLOR_HIGHLIGHTTEXT,
    };

    const CARD: u32 = 0xff0b1519;
    const ACCENT: u32 = 0xff22d3ee;
    const LONG: &str = "Những ngày mưa trên phố cũ và ánh đèn cuối ngõ (bản thu trực tiếp)";

    fn open(dpi: u32) -> (Ui, Receiver<UiAction>) {
        let (send, receive) = channel();
        let ui = Ui::open(move |action| send.send(action).unwrap()).unwrap();
        ui.state.apply_settings(Settings {
            transparency: true,
            high_contrast: false,
            animations: true,
        });
        let to = RECT {
            left: 0,
            top: 0,
            right: scale(1080, dpi),
            bottom: scale(760, dpi),
        };
        let to = &to as *const RECT as isize;
        unsafe {
            SendMessageW(
                ui.state.window,
                WM_DPICHANGED,
                (dpi << 16 | dpi) as usize,
                to,
            )
        };
        // Every row of the tests fits, and the icons have round positions.
        for id in LISTS {
            resize(&ui, id, 300, 320);
        }
        (ui, receive)
    }

    fn resize(ui: &Ui, id: Id, width: i32, height: i32) {
        let dpi = ui.state.painter.dpi();
        let (width, height) = (scale(width, dpi), scale(height, dpi));
        unsafe { MoveWindow(ui.state[id], 0, 0, width, height, 0) };
    }

    fn track(row: usize) -> Option<TrackRow> {
        Some(TrackRow {
            number: row + 11,
            title: format!("Song {row}"),
            listens: Some(row as u64),
        })
    }

    fn playlist(state: PlaylistState, count: Option<usize>) -> PlaylistRow {
        PlaylistRow {
            name: "Chill evenings".into(),
            favourites: false,
            selected: true,
            count,
            state,
            can_retry: true,
        }
    }

    fn model() -> ViewState {
        let playlists = vec![
            PlaylistRow {
                favourites: true,
                selected: false,
                ..playlist(PlaylistState::Ready { unavailable: 0 }, Some(8))
            },
            playlist(PlaylistState::Ready { unavailable: 2 }, Some(1_234)),
            playlist(PlaylistState::Reading(40), None),
            playlist(PlaylistState::Failed("Private playlist".into()), None),
        ];
        ViewState {
            playlists: Rows::new(playlists.len(), |row| format!("Selected · List {row}")),
            playlist_rows: Rc::new(playlists),
            tracks: Rows::new(5, |row| format!("Song {row}")),
            track_row: Rc::new(track),
            track_favourite: Rc::new(|row| row == 1),
            opening: Rows::new(3, |row| format!("Song {row}")),
            queue: Rows::new(5, |row| format!("Song {row}")),
            queue_row: Rc::new(track),
            queue_favourite: Rc::new(|row| row == 1),
            queue_cursor: Some(2),
            ..ViewState::default()
        }
    }

    fn row_rect(list: HWND, row: usize) -> RECT {
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        rect.left = LVIR_BOUNDS as i32;
        let found =
            unsafe { SendMessageW(list, LVM_GETITEMRECT, row, &mut rect as *mut _ as isize) };
        assert_ne!(found, 0);
        rect
    }

    fn picture(list: HWND) -> Bitmap {
        let mut client: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(list, &mut client) };
        let bitmap = Bitmap::new(client.right, client.bottom);
        unsafe {
            SendMessageW(
                list,
                WM_PRINTCLIENT,
                bitmap.hdc as usize,
                PRF_CLIENT as isize,
            )
        };
        bitmap
    }

    fn mouse(list: HWND, message: u32, x: i32, y: i32) {
        unsafe { SendMessageW(list, message, 0, (y << 16 | x) as isize) };
    }

    fn click(list: HWND, x: i32, y: i32) {
        unsafe {
            mouse(list, WM_MOUSEMOVE, x, y);
            // The list view can pump mouse-up itself while checking for a drag.
            PostMessageW(list, WM_LBUTTONUP, 0, (y << 16 | x) as isize);
            mouse(list, WM_LBUTTONDOWN, x, y);
            let mut message = std::mem::zeroed();
            if PeekMessageW(&mut message, list, WM_LBUTTONUP, WM_LBUTTONUP, PM_REMOVE) != 0 {
                DispatchMessageW(&message);
            }
        }
    }

    #[test]
    fn recording_search_folder_and_dismissals_target_visible_songs() {
        let (mut ui, receive) = open(96);
        let song = |name: &str, artist: &str, recorded: bool| RecordingRow {
            track: TrackId::Spotify(name.into()),
            public: true,
            title: name.into(),
            label: format!("{name} · {artist}"),
            video: recorded.then(|| VideoId("aaaaaaaaaaa".into())),
            candidates: vec![],
        };
        let pending = song("Đêm", "Hồng", false);
        let saved = song("Saved", "Artist", true);
        let removed = TrackId::YouTube(VideoId("bbbbbbbbbbb".into()));
        let mut model = ViewState {
            recordings: Rc::new(vec![
                song("First", "Artist", false),
                pending.clone(),
                saved.clone(),
            ]),
            unavailable: Rows::new(1, |_| "Gone".into()),
            unavailable_keys: Rc::new(vec![removed.clone()]),
            ..model()
        };
        ui.render(&model);
        let button = |ui: &Ui, id| {
            ui.state.command(id as u16);
        };
        button(&ui, Id::ToggleRecordings);
        let list = ui.state[Id::Recordings];
        let count = || unsafe { SendMessageW(list, LVM_GETITEMCOUNT, 0, 0) };
        assert_eq!(count(), 2);
        let search = ui.state[Id::ReviewSearch];
        set_text(search, "hong DEM");
        assert_eq!(count(), 1);
        assert_eq!(ui.state.label(Id::Recordings, 0), pending.label);
        assert_eq!(ui.state.track_title(Id::Recordings, 0), Some("Đêm".into()));
        assert_eq!(ui.state.track_title(Id::Recordings, 1), None);
        let icon = |ui: &Ui, id: Id| {
            ui.state
                .content(id, 0, row_rect(ui.state[id], 0))
                .icons
                .remove(0)
        };
        let trash = icon(&ui, Id::Recordings);
        assert_eq!(trash.icon, Icon::Trash);
        click(list, trash.area.left + 10, trash.area.top + 10);
        assert_eq!(
            receive.try_recv().unwrap(),
            UiAction::DismissReview(pending.track.clone(), true)
        );
        set_text(search, "");
        focus(list, 1);
        set_text(ui.state[Id::Video], "aaaaaaaaaaa");
        Rc::make_mut(&mut model.recordings).insert(0, song("New", "Artist", false));
        ui.render(&model);
        assert_eq!(ui.state.selected_recording(), Some(pending));
        assert_eq!(get_text(ui.state[Id::Video]), "aaaaaaaaaaa");
        button(&ui, Id::ToggleRecorded);
        assert_eq!(count(), 1);
        assert_eq!(ui.state.label(Id::Recordings, 0), saved.label);
        assert_eq!(
            ui.state.track_title(Id::Recordings, 0),
            Some("Saved".into())
        );
        assert!(get_text(ui.state[Id::Video]).is_empty());
        let row = row_rect(list, 0);
        click(list, 24, (row.top + row.bottom) / 2);
        assert_eq!(
            get_text(ui.state[Id::Video]),
            "https://www.youtube.com/watch?v=aaaaaaaaaaa"
        );
        set_text(ui.state[Id::Video], "https://youtu.be/bbbbbbbbbbb");
        let action = ui.state.command(Id::ConfirmRecording as u16);
        assert_eq!(
            action,
            Some(UiAction::ConfirmRecording(
                saved.track.clone(),
                true,
                VideoId("bbbbbbbbbbb".into()),
            ))
        );
        let trash = ui.state.icons(Id::Recordings, 0, row).remove(1);
        assert_eq!(trash.icon, Icon::Trash);
        click(list, trash.area.left + 10, trash.area.top + 10);
        assert_eq!(
            receive.try_recv().unwrap(),
            UiAction::ForgetRecording(saved.track.clone(), true, VideoId("aaaaaaaaaaa".into()))
        );
        let check = icon(&ui, Id::Recordings);
        assert_eq!(check.icon, Icon::Check);
        assert!(check.action.is_none());
        let pixels = picture(list);
        // The diagonal glyph is antialiased against the dark background.
        let mut cyan = 0;
        let mut brightest = 0;
        for x in check.area.left..check.area.right {
            for y in check.area.top..check.area.bottom {
                let pixel = pixels.pixel(x, y);
                if pixel & 255 > brightest & 255 {
                    brightest = pixel;
                }
                if (pixel >> 16) & 255 < 60 && (pixel >> 8) & 255 > 135 && pixel & 255 > 155 {
                    cyan += 1;
                }
            }
        }
        assert!(cyan >= 6, "{cyan} cyan pixels, peak {brightest:08x}");
        button(&ui, Id::ToggleRecorded);
        assert_eq!(count(), 3);
        button(&ui, Id::ToggleUnavailable);
        assert_eq!(
            ui.state.track_title(Id::Unavailable, 0),
            Some("Gone".into())
        );
        let trash = icon(&ui, Id::Unavailable);
        click(
            ui.state[Id::Unavailable],
            trash.area.left + 10,
            trash.area.top + 10,
        );
        assert_eq!(
            receive.try_recv().unwrap(),
            UiAction::DismissUnavailable(removed)
        );
        model.recordings = Rc::new(vec![saved]);
        ui.render(&model);
        assert_eq!(get_text(ui.state[Id::ToggleRecordings]), "Recorded (1)");
        button(&ui, Id::ToggleRecordings);
        assert_eq!(icon(&ui, Id::Recordings).icon, Icon::Check);
    }

    #[test]
    fn saved_link_trash_and_title_have_separate_click_targets() {
        let (ui, receive) = open(96);
        let link = SavedPlaylist {
            id: crate::catalog::PlaylistId::YouTube("PLone".into()),
            details: Some(("My saved playlist".into(), 3)),
        };
        ui.show_saved_links(vec![link.clone()]);
        let list = ui.state[Id::SavedPlaylists];
        let row = row_rect(list, 0);
        let content = ui.state.content(Id::SavedPlaylists, 0, row);
        assert_eq!(content.meta, "3 tracks");
        let trash = &content.icons[0];
        assert_eq!(trash.icon, Icon::Trash);
        let y = (row.top + row.bottom) / 2;
        click(list, (trash.area.left + trash.area.right) / 2, y);
        assert_eq!(
            receive.try_recv().unwrap(),
            UiAction::ForgetLink(link.id.clone())
        );
        assert!(get_text(ui.state[Id::Input]).is_empty());
        click(list, content.title_area.left + 2, y);
        assert_eq!(get_text(ui.state[Id::Input]), link.id.provider_link());
        assert!(!ui.state.saved_panel_open());
    }

    fn focus(list: HWND, row: usize) {
        let mut item: LVITEMW = unsafe { std::mem::zeroed() };
        item.stateMask = LVIS_SELECTED | LVIS_FOCUSED;
        item.state = item.stateMask;
        unsafe {
            SetFocus(list);
            SendMessageW(list, LVM_SETITEMSTATE, row, &item as *const _ as isize);
        }
    }

    /// Sends a key the way the message loop does.
    fn press(list: HWND, key: u16, alt: bool) {
        let down = if alt { WM_SYSKEYDOWN } else { WM_KEYDOWN };
        let message = windows::Win32::UI::WindowsAndMessaging::MSG {
            hwnd: windows::Win32::Foundation::HWND(list),
            message: down,
            wParam: windows::Win32::Foundation::WPARAM(key as usize),
            lParam: windows::Win32::Foundation::LPARAM(1),
            ..Default::default()
        };
        assert!(navigate(&message));
        unsafe {
            let mut message = std::mem::zeroed();
            while PeekMessageW(&mut message, list, WM_CHAR, WM_CHAR, PM_REMOVE) != 0 {
                DispatchMessageW(&message);
            }
        }
    }

    fn focused(list: HWND) -> isize {
        unsafe { SendMessageW(list, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize) }
    }

    fn row_text(list: HWND, row: usize) -> String {
        let mut text = [0u16; 600];
        let mut item: LVITEMW = unsafe { std::mem::zeroed() };
        item.pszText = text.as_mut_ptr();
        item.cchTextMax = text.len() as i32;
        let len =
            unsafe { SendMessageW(list, LVM_GETITEMTEXTW, row, &mut item as *mut _ as isize) };
        String::from_utf16(&text[..len as usize]).unwrap()
    }

    /// Pixels in `x` and `y` that are not `background`.
    fn ink(
        picture: &Bitmap,
        x: std::ops::Range<i32>,
        y: std::ops::Range<i32>,
        background: u32,
    ) -> Vec<(i32, i32)> {
        y.flat_map(|y| x.clone().map(move |x| (x, y)))
            .filter(|&(x, y)| picture.pixel(x, y) != background)
            .collect()
    }

    #[test]
    fn counts_and_plays_are_short() {
        let counts = [0, 412, 999, 1_000, 1_234, 1_999, 12_345, 100_000].map(count_text);
        assert_eq!(
            counts,
            ["0", "412", "999", "1k", "1.2k", "1.9k", "12.3k", "100k"]
        );
        let plays = [None, Some(0), Some(1), Some(17)].map(plays_text);
        assert_eq!(plays, ["", "new", "1 play", "17 plays"]);
    }

    #[test]
    fn rows_fill_the_list_at_the_designed_height() {
        for dpi in [96, 120, 144] {
            let (mut ui, _receive) = open(dpi);
            ui.render(&ViewState {
                tracks: Rows::new(100, |_| String::new()),
                ..model()
            });
            for id in [Id::Playlists, Id::Tracks, Id::Opening, Id::Queue] {
                for width in [300, 400, 200] {
                    resize(&ui, id, width, 320);
                    let list = ui.state[id];
                    let mut client: RECT = unsafe { std::mem::zeroed() };
                    unsafe { GetClientRect(list, &mut client) };
                    let row = row_rect(list, 1);
                    let height = if id as u16 == Id::Playlists as u16 {
                        40
                    } else {
                        38
                    };
                    assert_eq!(row.bottom - row.top, scale(height, dpi));
                    assert_eq!(row_rect(list, 0).top, 0);
                    assert_eq!((row.left, row.right), (0, client.right));
                    let style = unsafe { GetWindowLongPtrW(list, GWL_STYLE) } as u32;
                    assert_eq!(style & WS_HSCROLL, 0);
                }
            }
        }
    }

    #[test]
    fn no_line_is_left_between_or_below_the_rows() {
        let (mut ui, _receive) = open(96);
        ui.render(&model());
        for id in [Id::Tracks, Id::Opening, Id::Unavailable] {
            let picture = picture(ui.state[id]);
            let top = if id as u16 == Id::Unavailable as u16 {
                1
            } else {
                5 * 38
            };
            let lines = ink(&picture, 0..300, top..320, 0xffffffff)
                .into_iter()
                .filter(|&(x, y)| picture.pixel(x, y) & 0xffffff != CARD & 0xffffff)
                .collect::<Vec<_>>();
            assert_eq!(lines, [], "{}", id as u16);
        }
    }

    #[test]
    fn long_vietnamese_title_ellipsizes() {
        let (mut ui, _receive) = open(96);
        ui.render(&ViewState {
            track_row: Rc::new(|row| {
                Some(TrackRow {
                    number: 1,
                    title: [LONG, "Ế Ẫ Ộ Ự Ỵ", "Ế Ẫ Ộ Ự Ỵ"][row.min(2)].into(),
                    listens: None,
                })
            }),
            ..model()
        });
        let picture = picture(ui.state[Id::Tracks]);
        // The heart starts at 222. The title keeps 12 away from it and ends in three dots, which
        // leave the upper half of the row empty.
        let end = ink(&picture, 150..222, 0..38, CARD);
        let right = end.iter().map(|&(x, _)| x).max().unwrap();
        assert!((200..210).contains(&right), "ends at {right}");
        let dots: Vec<_> = end.iter().filter(|&&(x, _)| x > right - 8).collect();
        assert!(dots.iter().all(|&&(_, y)| y > 19), "{dots:?}");

        // Stacked marks and the dot below look as they do with twice the room.
        let free = Bitmap::new(300, 76);
        let painter = &ui.state.painter;
        let rect = RECT {
            left: 50,
            top: 0,
            right: 210,
            bottom: 76,
        };
        painter.paint(null_mut(), Some(free.hdc), POINT { x: 0, y: 0 }, || {
            painter.text("Ế Ẫ Ộ Ự Ỵ", rect, Type::Body, theme::TEXT_PRIMARY)
        });
        let background = free.pixel(0, 0);
        let rows = |ink: Vec<(i32, i32)>, top| {
            let lines = ink.iter().map(|&(_, y)| y - top);
            (lines.clone().min().unwrap(), lines.max().unwrap())
        };
        assert_eq!(
            rows(ink(&picture, 50..210, 38..76, CARD), 38),
            rows(ink(&free, 50..210, 0..76, background), 19)
        );
    }

    #[test]
    fn playing_row_draws_accent_bar() {
        let (mut ui, _receive) = open(96);
        ui.render(&model());
        let picture = picture(ui.state[Id::Queue]);
        let middle = |row: i32| row * 38 + 19;
        assert_eq!(picture.pixel(1, middle(2)), ACCENT);
        // `glass.selected` over the card.
        assert_eq!(picture.pixel(200, middle(2) + 12), 0xff0e343b);
        // The equaliser stands left of the heart.
        assert!(
            ink(&picture, 250..264, 76..114, 0xff0e343b)
                .iter()
                .filter(|&&(x, y)| picture.pixel(x, y) == ACCENT)
                .count()
                > 20
        );
        for row in [0, 1, 3, 4] {
            assert_eq!(picture.pixel(1, middle(row)), CARD);
            assert_eq!(picture.pixel(200, middle(row) + 12), CARD);
        }
        // Played titles are dimmer than the ones to come.
        let brightest = |row: i32| {
            ink(&picture, 44..120, row * 38..row * 38 + 38, CARD)
                .into_iter()
                .map(|(x, y)| picture.pixel(x, y) & 0xff)
                .max()
                .unwrap()
        };
        assert!(brightest(1) <= 0xb0);
        assert!(brightest(3) > 0xc0);
    }

    #[test]
    fn playlist_rows_show_progress_and_failure() {
        let (mut ui, _receive) = open(96);
        ui.render(&model());
        let picture = picture(ui.state[Id::Playlists]);
        let has = |row: i32, colour| {
            !ink(&picture, 0..300, row * 40..row * 40 + 40, CARD)
                .into_iter()
                .all(|(x, y)| picture.pixel(x, y) != colour)
        };
        // The dot of a selected list, the line while reading.
        assert_eq!(picture.pixel(19, 60), ACCENT);
        assert_ne!(picture.pixel(19, 20), ACCENT);
        assert_ne!(picture.pixel(150, 79), ACCENT);
        assert_eq!(picture.pixel(150, 119), ACCENT);
        assert_eq!(
            [1, 2, 3].map(|row| has(row, 0xffff6b81)),
            [false, false, true]
        );
    }

    #[test]
    fn playlist_warnings_fit_the_library_with_its_scrollbar() {
        let (mut ui, _) = open(96);
        resize(&ui, Id::Playlists, 216, 120);
        ui.render(&model());
        let mut client: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(ui.state[Id::Playlists], &mut client) };
        assert!(client.right < 216);
        let width = client.right - 16;
        for warning in [
            crate::catalog::VIDEO_LINK_HINT,
            crate::catalog::PLAYLIST_LINK_HINT,
            &crate::source::SourceError::PrivatePlaylist.to_string(),
        ] {
            let (used, height) = ui
                .state
                .painter
                .measure(warning, Type::Status, width as f32);
            assert!(used <= width);
            assert_eq!(
                height,
                ui.state.painter.measure("M", Type::Status, width as f32).1,
                "{warning}"
            );
        }
    }

    #[test]
    fn a_circle_turns_while_a_playlist_is_read() {
        let (mut ui, _receive) = open(96);
        let list = ui.state[Id::Playlists];
        // Around the mark of the row that is read, and of the one above.
        let circle = |row: i32| -> Vec<u32> {
            let picture = picture(list);
            let spots = (row * 40 + 11..row * 40 + 29).flat_map(|y| (10..28).map(move |x| (x, y)));
            spots.map(|(x, y)| picture.pixel(x, y)).collect()
        };
        let running = || unsafe { KillTimer(list, SPIN_TIMER) } != 0;
        let pause = || std::thread::sleep(std::time::Duration::from_millis(250));
        ui.render(&model());
        let (read, ready) = (circle(2), circle(1));
        pause();
        assert!(circle(2) != read && circle(1) == ready);

        // A step repaints only the mark.
        unsafe {
            ValidateRect(list, null());
            SendMessageW(list, WM_TIMER, SPIN_TIMER, 0);
            let mut stale: RECT = std::mem::zeroed();
            GetUpdateRect(list, &mut stale, 0);
            assert_eq!((stale.left, stale.right), (10, 28));
            assert!(stale.top >= 80 && stale.bottom <= 120);
        }
        assert!(running());

        ui.render(&model());
        ui.render(&ViewState::default());
        assert!(!running(), "nothing is read");

        ui.state.apply_settings(Settings {
            animations: false,
            ..ui.state.settings.get()
        });
        ui.render(&model());
        assert!(!running(), "Windows animations are off");
        let still = circle(2);
        pause();
        assert!(circle(2) == still && still != circle(1));
    }

    #[test]
    fn icons_answer_where_they_are_drawn() {
        use UiAction::*;
        for dpi in [96, 144] {
            let (mut ui, receive) = open(dpi);
            ui.render(&model());
            // The left edge of each 28 x 28 icon in a row of 300, and what a click beside it does.
            for (id, row, icons, beside) in [
                (
                    Id::Tracks,
                    1,
                    vec![(222, ToggleFavouriteTrack(1)), (262, AddOpening(1))],
                    None,
                ),
                (
                    Id::Queue,
                    3,
                    vec![(268, ToggleFavouriteQueueRow(3))],
                    Some(PlayQueueRow(3)),
                ),
                (
                    Id::Opening,
                    1,
                    vec![
                        (198, MoveOpeningUp(1)),
                        (230, MoveOpeningDown(1)),
                        (262, RemoveOpening(1)),
                    ],
                    None,
                ),
                (
                    Id::Playlists,
                    2,
                    vec![(262, CancelImport(2))],
                    Some(TogglePlaylist(2)),
                ),
                (
                    Id::Playlists,
                    3,
                    vec![(262, RetryImport(3))],
                    Some(TogglePlaylist(3)),
                ),
            ] {
                let list = ui.state[id];
                let area = row_rect(list, row);
                let middle = (area.top + area.bottom) / 2;
                let half = scale(28, dpi) / 2;
                mouse(list, WM_MOUSEMOVE, scale(60, dpi), middle);
                let picture = picture(list);
                let background = picture.pixel(scale(icons[0].0, dpi) - 2, middle - half);
                for (left, action) in icons {
                    let (left, right) = (scale(left, dpi), scale(left, dpi) + scale(28, dpi));
                    let drawn = ink(
                        &picture,
                        left..right,
                        middle - half..middle + half,
                        background,
                    );
                    let centre = |values: Vec<i32>| {
                        (values.iter().min().unwrap() + values.iter().max().unwrap()) / 2
                    };
                    let x = centre(drawn.iter().map(|&(x, _)| x).collect());
                    let y = centre(drawn.iter().map(|&(_, y)| y).collect());
                    let limit = scale(2, dpi);
                    assert!((x - (left + right) / 2).abs() <= limit, "{action:?} at {x}");
                    assert!((y - middle).abs() <= limit, "{action:?} at {y}");

                    for (x, y) in [
                        (left + 1, middle - half + 1),
                        (right - 2, middle + half - 2),
                    ] {
                        click(list, x, y);
                        let sent: Vec<_> = receive.try_iter().collect();
                        assert_eq!(sent, std::slice::from_ref(&action));
                    }
                    for (x, y) in [
                        (left - 2, middle),
                        (right + 1, middle),
                        (left + 5, middle - half - 2),
                    ] {
                        click(list, x, y);
                        let sent: Vec<_> = receive.try_iter().collect();
                        assert_eq!(sent, Vec::from_iter(beside.clone()), "beside {action:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_line_that_is_no_link_cannot_be_imported_again() {
        let (mut ui, receive) = open(96);
        let failed = |can_retry| PlaylistRow {
            can_retry,
            ..playlist(PlaylistState::Failed("Enter a link".into()), None)
        };
        ui.render(&ViewState {
            playlists: Rows::new(2, |_| String::new()),
            playlist_rows: Rc::new(vec![failed(true), failed(false)]),
            ..model()
        });
        let list = ui.state[Id::Playlists];
        click(list, 276, 20);
        // Each failed link occupies a header and an inline text row.
        assert_eq!(unsafe { SendMessageW(list, LVM_GETITEMCOUNT, 0, 0) }, 4);
        assert!(!ink(&picture(list), 10..100, 40..80, CARD).is_empty());
        click(list, 276, 100);
        let sent: Vec<_> = receive.try_iter().collect();
        assert_eq!(
            sent,
            [UiAction::RetryImport(0), UiAction::TogglePlaylist(1)]
        );
        ui.render(&ViewState {
            playlists: Rows::new(2, |_| String::new()),
            playlist_rows: Rc::new(vec![
                failed(true),
                playlist(PlaylistState::Failed(String::new()), None),
            ]),
            ..model()
        });
        assert_eq!(unsafe { SendMessageW(list, LVM_GETITEMCOUNT, 0, 0) }, 3);
    }

    #[test]
    fn the_ends_of_the_opening_list_do_not_move() {
        let (mut ui, receive) = open(96);
        ui.render(&model());
        let list = ui.state[Id::Opening];
        click(list, 212, 19);
        click(list, 244, 2 * 38 + 19);
        assert_eq!(receive.try_iter().count(), 0);
    }

    #[test]
    fn second_click_of_a_double_click_counts_on_an_icon() {
        let (mut ui, receive) = open(96);
        ui.render(&model());
        let queue = ui.state[Id::Queue];
        for (x, expected) in [
            (282, vec![UiAction::ToggleFavouriteQueueRow(3); 2]),
            (100, vec![UiAction::PlayQueueRow(3)]),
        ] {
            click(queue, x, 3 * 38 + 19);
            mouse(queue, WM_LBUTTONDBLCLK, x, 3 * 38 + 19);
            mouse(queue, WM_LBUTTONUP, x, 3 * 38 + 19);
            assert_eq!(receive.try_iter().collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn keys_reach_every_row_action() {
        use UiAction::*;
        let (mut ui, receive) = open(96);
        ui.render(&model());
        for (id, key, alt, expected) in [
            (Id::Playlists, VK_SPACE, false, TogglePlaylist(1)),
            (Id::Playlists, VK_RETURN, false, TogglePlaylist(1)),
            (Id::Playlists, VK_DELETE, false, CancelImport(1)),
            (Id::Playlists, VK_F5, false, RetryImport(1)),
            (Id::Tracks, VK_RETURN, false, AddOpening(1)),
            (Id::Tracks, VK_H, false, ToggleFavouriteTrack(1)),
            (Id::Queue, VK_RETURN, false, PlayQueueRow(1)),
            (Id::Queue, VK_H, false, ToggleFavouriteQueueRow(1)),
            (Id::Opening, VK_DELETE, false, RemoveOpening(1)),
            (Id::Opening, VK_UP, true, MoveOpeningUp(1)),
            (Id::Opening, VK_DOWN, true, MoveOpeningDown(1)),
        ] {
            let list = ui.state[id];
            focus(list, 1);
            press(list, key, alt);
            let sent: Vec<_> = receive.try_iter().collect();
            assert_eq!(sent, [expected]);
            // The focus follows a moved row, and no letter jumps to another one.
            let moved = if alt {
                if key == VK_UP {
                    0
                } else {
                    2
                }
            } else {
                1
            };
            assert_eq!(focused(list), moved);
        }
        // Tab into a list that never had a focused row.
        ui.render(&ViewState::default());
        ui.render(&model());
        unsafe { SetFocus(ui.state[Id::Input]) };
        unsafe { SetFocus(ui.state[Id::Tracks]) };
        press(ui.state[Id::Tracks], VK_RETURN, false);
        assert_eq!(receive.try_recv(), Ok(AddOpening(0)));
        // Plain arrows still move between rows.
        focus(ui.state[Id::Opening], 1);
        press(ui.state[Id::Opening], VK_DOWN, false);
        assert_eq!(focused(ui.state[Id::Opening]), 2);
        assert_eq!(receive.try_iter().count(), 0);
    }

    #[test]
    fn delete_can_empty_the_opening_list() {
        let (mut ui, receive) = open(96);
        let list = ui.state[Id::Opening];
        ui.render(&model());
        focus(list, 2);
        for left in [2, 1, 0] {
            press(list, VK_DELETE, false);
            assert_eq!(receive.try_recv(), Ok(UiAction::RemoveOpening(left)));
            ui.render(&ViewState {
                opening: Rows::new(left, |_| String::new()),
                ..model()
            });
        }
        press(list, VK_DELETE, false);
        assert!(receive.try_recv().is_err());
    }

    #[test]
    fn hover_repaints_only_the_rows_it_touches() {
        let (mut ui, _receive) = open(96);
        ui.render(&model());
        let list = ui.state[Id::Tracks];
        let dirty = |x, y| {
            unsafe { ValidateRect(list, null()) };
            mouse(list, WM_MOUSEMOVE, x, y);
            let mut rect: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetUpdateRect(list, &mut rect, 0) };
            (rect.top, rect.bottom)
        };
        assert_eq!(dirty(100, 50), (38, 76));
        let picture_with_hover = picture(list);
        assert_eq!(picture_with_hover.pixel(150, 42), 0xff0d242a);
        assert_eq!(picture_with_hover.pixel(150, 80), CARD);
        assert_eq!(dirty(110, 55), (0, 0));
        // Onto the heart, then to the next row.
        assert_eq!(dirty(236, 57), (38, 76));
        assert_eq!(dirty(236, 90), (38, 114));
        unsafe { ValidateRect(list, null()) };
        mouse(list, WM_MOUSELEAVE, 0, 0);
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetUpdateRect(list, &mut rect, 0) };
        assert_eq!((rect.top, rect.bottom), (76, 114));
        assert_eq!(picture(list).pixel(150, 80), CARD);
    }

    #[test]
    fn scrolling_moves_the_hover_to_the_row_under_the_pointer() {
        let (mut ui, _receive) = open(96);
        ui.render(&ViewState {
            tracks: Rows::new(100, |_| String::new()),
            ..model()
        });
        let list = ui.state[Id::Tracks];
        mouse(list, WM_MOUSEMOVE, 100, 50);
        let notch_down = (-120isize << 16) as usize;
        for (message, wparam, lparam) in [(LVM_SCROLL, 0, 3 * 38), (WM_MOUSEWHEEL, notch_down, 0)] {
            let before = row_rect(list, 0).top;
            unsafe { SendMessageW(list, message, wparam, lparam) };
            assert!(row_rect(list, 0).top < before);
            let picture = picture(list);
            assert_eq!(picture.pixel(150, 42), 0xff0d242a);
            assert_eq!(picture.pixel(150, 4), CARD);
            assert_eq!(picture.pixel(150, 80), CARD);
        }
    }

    fn with_tracks(count: usize) -> ViewState {
        ViewState {
            tracks: Rows::new(count, |_| String::new()),
            ..model()
        }
    }

    /// The first visible row, after checking that exactly the rows in view are drawn.
    fn drawn_from(list: HWND, count: i32) -> isize {
        let mut client: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(list, &mut client) };
        let top = unsafe { SendMessageW(list, LVM_GETTOPINDEX, 0, 0) };
        assert!(top >= 0, "top index {top}");
        let picture = picture(list);
        for y in (0..client.bottom - 37).step_by(38) {
            let drawn = !ink(&picture, 0..client.right, y..y + 38, CARD).is_empty();
            assert_eq!(drawn, top as i32 + y / 38 < count, "{count} rows, y {y}");
        }
        let style = unsafe { GetWindowLongPtrW(list, GWL_STYLE) } as u32;
        assert_eq!(style & WS_HSCROLL, 0);
        if count > 0 {
            assert_eq!(row_rect(list, top as usize).right, client.right);
        }
        top
    }

    #[test]
    fn a_scrolled_list_that_shrinks_keeps_its_rows_visible() {
        for (from, scrolled, to) in [
            (100, 83, 5),
            (12, 3, 8),
            (1000, 893, 3),
            (100, 83, 50),
            (100, 83, 0),
        ] {
            let (mut ui, _receive) = open(96);
            ui.render(&with_tracks(from));
            let list = ui.state[Id::Tracks];
            unsafe { SendMessageW(list, LVM_SCROLL, 0, scrolled * 38) };
            assert_eq!(drawn_from(list, from as i32), scrolled);
            ui.render(&with_tracks(to));
            drawn_from(list, to as i32);
            // It can grow and scroll again.
            ui.render(&with_tracks(from));
            unsafe { SendMessageW(list, LVM_ENSUREVISIBLE, 0, 0) };
            assert_eq!(drawn_from(list, from as i32), 0);
        }
    }

    #[test]
    fn a_scrolled_list_that_is_resized_keeps_its_rows_visible() {
        let (mut ui, _receive) = open(96);
        ui.render(&with_tracks(12));
        let list = ui.state[Id::Tracks];
        for (width, height) in [(300, 600), (200, 600), (400, 460), (250, 400)] {
            resize(&ui, Id::Tracks, 300, 320);
            unsafe { SendMessageW(list, LVM_SCROLL, 0, 4 * 38) };
            assert_eq!(drawn_from(list, 12), 4);
            resize(&ui, Id::Tracks, width, height);
            drawn_from(list, 12);
        }
        // Smaller rows after a DPI change, in a window of the same size.
        let to = RECT {
            left: 0,
            top: 0,
            right: 1500,
            bottom: 1000,
        };
        let set_dpi = |dpi: usize| unsafe {
            let to = &to as *const RECT as isize;
            SendMessageW(ui.state.window, WM_DPICHANGED, dpi << 16 | dpi, to)
        };
        set_dpi(144);
        unsafe { SendMessageW(list, LVM_ENSUREVISIBLE, 11, 0) };
        assert!(unsafe { SendMessageW(list, LVM_GETTOPINDEX, 0, 0) } > 0);
        set_dpi(96);
        assert_eq!(drawn_from(list, 12), 0);
    }

    #[test]
    fn focus_lost_with_its_row_returns_to_a_visible_row() {
        let (mut ui, receive) = open(96);
        let list = ui.state[Id::Tracks];
        for has_focus in [false, true] {
            ui.render(&with_tracks(100));
            focus(list, 90);
            unsafe {
                SendMessageW(list, LVM_ENSUREVISIBLE, 0, 0);
                if !has_focus {
                    SetFocus(ui.state[Id::TracksSearch]);
                }
            }
            ui.render(&with_tracks(30));
            unsafe { SetFocus(list) };
            let row = focused(list);
            assert_eq!(row, if has_focus { 29 } else { 0 });
            let area = row_rect(list, row as usize);
            assert!(area.top >= 0 && area.bottom <= 320, "row {row} is hidden");
            press(list, VK_RETURN, false);
            assert_eq!(receive.try_recv(), Ok(UiAction::AddOpening(row as usize)));
        }
    }

    #[test]
    fn double_click_on_retry_does_not_cancel() {
        let (mut ui, receive) = open(96);
        ui.render(&model());
        let list = ui.state[Id::Playlists];
        let y = 3 * 40 + 20;
        click(list, 276, y);
        assert_eq!(receive.try_recv(), Ok(UiAction::RetryImport(3)));
        let rows = (0..4).map(|_| playlist(PlaylistState::Queued, None));
        ui.render(&ViewState {
            playlist_rows: Rc::new(rows.collect()),
            ..model()
        });
        mouse(list, WM_LBUTTONDBLCLK, 276, y);
        mouse(list, WM_LBUTTONUP, 276, y);
        assert_eq!(receive.try_iter().count(), 0);
    }

    #[test]
    fn render_updates_the_hover_under_a_still_pointer() {
        let (mut ui, _receive) = open(96);
        ui.render(&model());
        let queue = ui.state[Id::Queue];
        let hover = |ui: &Ui| {
            let hover = ui.state.hover.get().unwrap();
            (hover.row, hover.icon)
        };
        mouse(queue, WM_MOUSEMOVE, 282, 3 * 38 + 19);
        assert_eq!(hover(&ui), (3, Some(Icon::Heart)));
        ui.render(&ViewState {
            queue_favourite: Rc::new(|_| true),
            ..model()
        });
        assert_eq!(hover(&ui), (3, Some(Icon::HeartFilled)));
        // The queue follows the playing row.
        mouse(queue, WM_MOUSEMOVE, 200, 133);
        ui.render(&ViewState {
            queue: Rows::new(100, |_| String::new()),
            queue_cursor: Some(60),
            ..model()
        });
        let under = row_at(queue, POINT { x: 200, y: 133 }).unwrap();
        assert!(under > 3);
        assert_eq!(hover(&ui).0, under);
        // A scrolled list shrinks.
        let tracks = ui.state[Id::Tracks];
        ui.render(&with_tracks(100));
        unsafe { SendMessageW(tracks, LVM_SCROLL, 0, 83 * 38) };
        mouse(tracks, WM_MOUSEMOVE, 100, 133);
        ui.render(&with_tracks(50));
        let under = row_at(tracks, POINT { x: 100, y: 133 }).unwrap();
        assert_eq!(hover(&ui).0, under);
        ui.render(&ViewState::default());
        assert!(ui.state.hover.get().is_none());
    }

    #[test]
    fn a_long_list_asks_only_for_visible_rows() {
        let (mut ui, _receive) = open(96);
        let asked = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&asked);
        ui.render(&ViewState {
            tracks: Rows::new(100_000, |_| String::new()),
            track_row: Rc::new(move |row| {
                seen.borrow_mut().push(row);
                track(row)
            }),
            ..model()
        });
        let list = ui.state[Id::Tracks];
        unsafe {
            UpdateWindow(list);
            asked.borrow_mut().clear();
            SendMessageW(list, LVM_SCROLL, 0, 50_000 * 38);
            UpdateWindow(list);
        }
        let asked = asked.borrow();
        assert!((1..=10).contains(&asked.len()), "{asked:?}");
        assert!(asked.iter().all(|row| (50_000..50_010).contains(row)));
    }

    #[test]
    fn row_text_keeps_title_and_state() {
        let (mut ui, _receive) = open(96);
        let reason = "Very long reason. ".repeat(20);
        let label = format!("Selected · Chill evenings · {reason}");
        let text = label.clone();
        ui.render(&ViewState {
            playlists: Rows::new(4, move |_| text.clone()),
            ..model()
        });
        let read = |id, row| row_text(ui.state[id], row);
        assert_eq!(read(Id::Playlists, 3), label);
        assert_eq!(read(Id::Tracks, 0), "Song 0, new");
        assert_eq!(read(Id::Tracks, 1), "Song 1, 1 play, favourite");
        assert_eq!(read(Id::Opening, 2), "Song 2");
        assert_eq!(read(Id::Queue, 1), "Song 1, favourite");
        // Paused, or not resumed yet.
        assert_eq!(read(Id::Queue, 2), "Song 2, current");
        ui.render(&ViewState {
            playing: true,
            ..model()
        });
        assert_eq!(row_text(ui.state[Id::Queue], 2), "Song 2, playing");
    }

    #[test]
    fn tips_name_icons_cut_titles_and_reasons() {
        let (mut ui, _receive) = open(96);
        ui.render(&ViewState {
            track_row: Rc::new(|row| {
                Some(TrackRow {
                    title: if row == 0 { LONG.into() } else { "Song".into() },
                    ..track(row)?
                })
            }),
            ..model()
        });
        let tip = |id, row: usize, x| {
            let list = ui.state[id];
            let area = row_rect(list, row);
            mouse(list, WM_MOUSEMOVE, x, (area.top + area.bottom) / 2);
            let mut text = [0u16; 200];
            let mut info: NMLVGETINFOTIPW = unsafe { std::mem::zeroed() };
            info.hdr.hwndFrom = list;
            info.hdr.code = LVN_GETINFOTIPW;
            info.pszText = text.as_mut_ptr();
            info.cchTextMax = text.len() as i32;
            info.iItem = row as i32;
            let info = &mut info as *mut _ as isize;
            unsafe { SendMessageW(ui.state.window, WM_NOTIFY, id as usize, info) };
            let len = text.iter().position(|unit| *unit == 0).unwrap();
            let style = unsafe { SendMessageW(list, LVM_GETEXTENDEDLISTVIEWSTYLE, 0, 0) };
            assert_ne!(style as u32 & LVS_EX_INFOTIP, 0);
            String::from_utf16(&text[..len]).unwrap()
        };
        assert_eq!(tip(Id::Tracks, 0, 100), LONG);
        assert_eq!(tip(Id::Tracks, 2, 100), "");
        assert_eq!(tip(Id::Tracks, 1, 236), "Remove from favourites");
        assert_eq!(tip(Id::Tracks, 2, 236), "Add to favourites");
        assert_eq!(tip(Id::Tracks, 2, 276), "Add to opening tracks");
        assert_eq!(tip(Id::Opening, 1, 212), "Move up");
        assert_eq!(tip(Id::Playlists, 3, 100), "Selected · List 3");
        assert_eq!(
            tip(Id::Playlists, 3, 276),
            "Retry import. Selected · List 3"
        );
    }

    #[test]
    fn high_contrast_rows_use_system_colours() {
        let (mut ui, _receive) = open(96);
        ui.state.apply_settings(Settings {
            transparency: true,
            high_contrast: true,
            animations: true,
        });
        ui.render(&model());
        let system = |index| 0xff000000 | unsafe { GetSysColor(index) }.swap_bytes() >> 8;
        let picture = picture(ui.state[Id::Queue]);
        assert_eq!(picture.pixel(200, 2 * 38 + 31), system(COLOR_HIGHLIGHT));
        assert_eq!(picture.pixel(1, 2 * 38 + 19), system(COLOR_HIGHLIGHTTEXT));
    }

    #[test]
    fn closing_the_window_frees_what_the_rows_used() {
        let (mut ui, _receive) = open(96);
        ui.render(&model());
        for id in LISTS {
            picture(ui.state[id]);
        }
        let factories = ui.state.painter.factories();
        drop(ui);
        assert_eq!(references(&factories.0), 1);
        assert_eq!(references(&factories.1), 1);
    }
}
