//! Images of a session. The bytes stay with the Harness. Lists draw small
//! copies, and only the image in the viewer is decoded at its full size.
use super::*;
use crate::view::fill;
use crate::{calls::Picture, slash::Line, view::*};
use std::{
    cell::Cell,
    collections::{HashMap, VecDeque},
    hash::{BuildHasher, BuildHasherDefault, DefaultHasher},
    io::Cursor,
    sync::Arc,
};

/// Twice the size of a thumbnail on screen, for dense displays.
const SMALL: (u32, u32) = (480, 360);
/// Thumbnails that stay in memory, each up to 0.7 MB.
const KEPT: usize = 128;
/// Decoding takes four bytes per pixel.
pub const PIXELS: f32 = 48e6;

/// An image and the copy of it that lists draw.
#[derive(Clone)]
pub struct Preview {
    full: Arc<Image>,
    small: Arc<Image>,
    width: f32,
    height: f32,
    /// Only the first frame of an animation, which would not fit in memory.
    still: bool,
}
/// Whether an image can be shown as it is. All frames of an animation are
/// decoded at once, and stay in memory while it plays.
fn plays(kind: image::ImageFormat, bytes: &[u8], most: usize) -> bool {
    use image::{AnimationDecoder, Frames, codecs::gif::GifDecoder, codecs::webp::WebPDecoder};

    let fits = |frames: Frames| frames.take(most + 1).count() <= most;
    let bytes = Cursor::new(bytes);
    match kind {
        image::ImageFormat::Gif => {
            GifDecoder::new(bytes).is_ok_and(|image| fits(image.into_frames()))
        }
        image::ImageFormat::WebP => WebPDecoder::new(bytes)
            .is_ok_and(|image| !image.has_animation() || fits(image.into_frames())),
        _ => true,
    }
}
impl Preview {
    /// Decodes the image, so this belongs in the background.
    pub fn read(format: ImageFormat, bytes: Vec<u8>) -> anyhow::Result<Self> {
        Self::within(PIXELS, format, bytes)
    }
    /// `most` is the number of pixels that may be in memory at once.
    fn within(most: f32, format: ImageFormat, bytes: Vec<u8>) -> anyhow::Result<Self> {
        use image::{DynamicImage, ImageDecoder, ImageReader};

        let kind = match format {
            ImageFormat::Jpeg => image::ImageFormat::Jpeg,
            ImageFormat::Webp => image::ImageFormat::WebP,
            ImageFormat::Gif => image::ImageFormat::Gif,
            _ => image::ImageFormat::Png,
        };
        let mut decoder = ImageReader::with_format(Cursor::new(&bytes), kind).into_decoder()?;
        let (width, height) = decoder.dimensions();
        let size = width as f32 * height as f32;
        anyhow::ensure!(size <= most, "图片尺寸过大");
        let orientation = decoder.orientation()?;
        let mut pixels = DynamicImage::from_decoder(decoder)?;
        pixels.apply_orientation(orientation);
        let (width, height) = (pixels.width(), pixels.height());
        let fits = width <= SMALL.0 && height <= SMALL.1;
        let png = |pixels: &DynamicImage| -> anyhow::Result<Arc<Image>> {
            let mut bytes = Vec::new();
            pixels.write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)?;
            Ok(Arc::new(Image::from_bytes(ImageFormat::Png, bytes)))
        };
        let still = !plays(kind, &bytes, (most / size.max(1.)) as usize);
        let full = if still {
            png(&pixels)?
        } else {
            Arc::new(Image::from_bytes(format, bytes))
        };
        // A list does not play animations, whose frames all stay in memory.
        let small = if fits && matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
            full.clone()
        } else {
            if !fits {
                pixels = pixels.thumbnail(SMALL.0, SMALL.1);
            }
            png(&pixels)?
        };
        Ok(Self {
            full,
            small,
            width: width as f32,
            height: height as f32,
            still,
        })
    }
}

/// Free the pixels of an image, in memory and on the graphics card.
fn release(image: Arc<Image>, w: &mut Window, cx: &mut App) {
    if let Some(pixels) = image.clone().get_render_image(w, cx) {
        cx.drop_image(pixels, Some(w));
    }
    image.remove_asset(cx);
}

enum Slot {
    Loading,
    /// The thumbnail, and the frame that drew it last.
    Ready(Arc<Image>, Cell<u64>),
    Failed(SharedString),
}

/// A path, and a hash of what the file held.
pub type Version = (std::path::PathBuf, Option<u64>);

/// A file that the next message takes along.
#[derive(Clone)]
pub struct Attached {
    /// Tells two choices of the same file apart.
    pub id: uuid::Uuid,
    pub path: std::path::PathBuf,
    /// What it held when it was chosen, or why it could not be read. This is
    /// what the user saw and what is sent, whatever the path holds by then.
    pub content: Result<Arc<[u8]>, String>,
    /// It was just chosen, and is not read yet. Until then, its draft is not
    /// sent.
    pub reading: bool,
    /// The line that it is sent with, if that begins with a name.
    pub line: Option<Line>,
    hash: Option<u64>,
    /// Set when the file is sent as an image, which can be checked before.
    preview: Option<Preview>,
}
/// Two choices of the same file are two attachments.
impl PartialEq for Attached {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Attached {
    pub fn chosen(path: std::path::PathBuf) -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            path,
            content: Err("附件还没有读完".into()),
            reading: true,
            line: None,
            hash: None,
            preview: None,
        }
    }
    #[cfg(test)]
    pub fn read(path: std::path::PathBuf) -> Self {
        Self::chosen(path).load()
    }
    /// Reads the file, so this belongs in the background.
    pub fn load(self) -> Self {
        let content = harness::read_file(&self.path);
        let bytes = content.as_ref().ok();
        let hasher = BuildHasherDefault::<DefaultHasher>::default();
        let hash = bytes.map(|bytes| hasher.hash_one(bytes));
        let preview = bytes.and_then(|bytes| {
            let format = harness::image_format(bytes)?;
            Preview::read(format, bytes.clone()).ok()
        });
        Self {
            content: content.map(Arc::from).map_err(|e| e.to_string()),
            reading: false,
            hash,
            preview,
            ..self
        }
    }
    /// The same for two choices, as long as the file did not change.
    pub fn version(&self) -> Version {
        (self.path.clone(), self.hash)
    }
    pub fn name(&self) -> String {
        let name = self.path.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }
    /// Free the thumbnail of a file that is not needed any more.
    pub fn release(self, w: &mut Window, cx: &mut App) {
        if let Some(preview) = self.preview {
            release(preview.small, w, cx);
        }
    }
}

pub struct Viewer {
    pictures: Arc<[Picture]>,
    index: usize,
    /// The image at its full size, once it has arrived.
    full: Option<Preview>,
    failed: SharedString,
    /// `None` fits the image into the window.
    zoom: Option<f32>,
    scroll: ScrollHandle,
}
impl Viewer {
    fn picture(&self) -> &Picture {
        &self.pictures[self.index]
    }
}

#[derive(Default)]
pub struct Store {
    slots: HashMap<Arc<str>, Slot>,
    /// Thumbnails that are ready, the oldest first.
    recent: VecDeque<Arc<str>>,
    frame: u64,
    pub viewer: Option<Viewer>,
}
impl Store {
    /// Returns thumbnails that are out of sight and too many.
    fn next_frame(&mut self) -> Vec<Arc<Image>> {
        self.frame += 1;
        let mut spare = self.recent.len().saturating_sub(KEPT);
        let mut dropped = Vec::new();
        self.recent.retain(|id| {
            // One that is on screen would be loaded again at once.
            let hidden = |slot: &mut Slot| {
                matches!(slot, Slot::Ready(_, drawn) if drawn.get() + 1 < self.frame)
            };
            if spare == 0 || !self.slots.get_mut(id).is_some_and(hidden) {
                return true;
            }
            spare -= 1;
            if let Some(Slot::Ready(image, _)) = self.slots.remove(id) {
                dropped.push(image);
            }
            false
        });
        dropped
    }
    fn insert(&mut self, id: Arc<str>, small: Result<Arc<Image>, SharedString>) {
        let known = matches!(self.slots.get(&id), Some(Slot::Ready(..)));
        let slot = match small {
            // The viewer asks for a picture again.
            _ if known => return,
            Ok(image) => {
                self.recent.push_back(id.clone());
                Slot::Ready(image, Cell::new(self.frame))
            }
            Err(reason) => Slot::Failed(reason),
        };
        self.slots.insert(id, slot);
    }
    /// Loads that were in flight will not be answered by a new connection.
    pub fn disconnected(&mut self) {
        self.slots.retain(|_, slot| matches!(slot, Slot::Ready(..)));
        if let Some(viewer) = self.viewer.as_mut().filter(|viewer| viewer.full.is_none()) {
            viewer.failed = "连接已断开".into();
        }
    }
}

/// Fit inside a box without enlarging small images.
fn fit(picture: &Picture, width: f32, height: f32) -> Size<Pixels> {
    let scale = (width / picture.width).min(height / picture.height).min(1.);
    size(px(picture.width * scale), px(picture.height * scale))
}

impl Desktop {
    fn load(&self, picture: &Picture) -> bool {
        let job = Job::Picture(self.session.clone(), picture.clone());
        self.jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send(job).is_ok())
    }
    fn load_missing(&mut self, pictures: &[Picture]) {
        for picture in pictures {
            if !self.pictures.slots.contains_key(&picture.id) {
                let slot = if self.load(picture) {
                    Slot::Loading
                } else {
                    Slot::Failed("未连接".into())
                };
                self.pictures.slots.insert(picture.id.clone(), slot);
            }
        }
    }
    pub fn picture_loaded(&mut self, id: Arc<str>, result: anyhow::Result<Preview>) {
        let result = result.map_err(|e| SharedString::from(e.to_string()));
        let viewer = self.pictures.viewer.as_mut();
        if let Some(viewer) = viewer.filter(|viewer| viewer.picture().id == id) {
            match &result {
                Ok(preview) => viewer.full = Some(preview.clone()),
                Err(reason) => viewer.failed = reason.clone(),
            }
        }
        self.pictures
            .insert(id, result.map(|preview| preview.small));
    }
    /// Count a frame, and free what was not drawn for a while.
    pub fn trim_pictures(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        for old in self.pictures.next_frame() {
            // This frame is not finished yet.
            w.defer(cx, move |w, cx| release(old, w, cx));
        }
    }
    /// Forget the attachment in the composer.
    pub fn detach(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(file) = self.attachment.take() {
            file.release(w, cx);
        }
    }
    pub fn thumbnails(
        &self,
        pictures: &Arc<[Picture]>,
        right: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        // Rows are drawn through a shared borrow. Ask for missing images
        // right after this frame.
        if pictures
            .iter()
            .any(|picture| !self.pictures.slots.contains_key(&picture.id))
        {
            let (missing, view) = (pictures.clone(), cx.weak_entity());
            cx.defer(move |cx| {
                let _ = view.update(cx, |this, cx| {
                    this.load_missing(&missing);
                    cx.notify();
                });
            });
        }
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .when(right, |x| x.justify_end())
            .children(pictures.iter().enumerate().map(|(index, picture)| {
                let bounds = fit(picture, 240., 180.);
                let all = pictures.clone();
                let frame = div()
                    .id(SharedString::from(format!(
                        "picture-{index}-{}",
                        picture.id
                    )))
                    .mark(format!("picture-{}", picture.id))
                    .w(bounds.width.max(px(48.)))
                    .h(bounds.height.max(px(48.)))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(rgb(LINE_COLOR))
                    .bg(rgb(PAPER))
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center();
                let slot = self.pictures.slots.get(&picture.id);
                if let Some(Slot::Ready(_, drawn)) = slot {
                    drawn.set(self.pictures.frame);
                }
                match slot {
                    Some(Slot::Ready(image, _)) => frame
                        .cursor_pointer()
                        // The frame does not clip to its rounded corners.
                        .child(
                            img(image.clone())
                                .size_full()
                                .rounded(px(9.))
                                .object_fit(ObjectFit::Contain),
                        )
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.open_viewer(all.clone(), index, w, cx);
                        })),
                    Some(Slot::Failed(reason)) => {
                        frame.p_2().child(small(format!("图片无法预览 · {reason}")))
                    }
                    _ => frame.child(small("加载中…")),
                }
            }))
    }
    #[cfg(all(test, not(windows)))]
    pub fn show_picture(
        &mut self,
        call: &Arc<str>,
        index: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pictures = self
            .timeline
            .calls
            .get(call)
            .unwrap()
            .pictures
            .clone()
            .into();
        self.open_viewer(pictures, index, w, cx);
    }
    fn open_viewer(
        &mut self,
        pictures: Arc<[Picture]>,
        index: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pictures.viewer = Some(Viewer {
            pictures,
            index,
            full: None,
            failed: SharedString::default(),
            zoom: None,
            scroll: ScrollHandle::new(),
        });
        self.load_full();
        w.focus(&self.overlay_focus, cx);
        cx.notify();
    }
    /// An image that the old connection still owed is loaded again, and so is
    /// each one that was drawn since.
    pub fn pictures_connected(&mut self) {
        let slots = &mut self.pictures.slots;
        slots.retain(|_, slot| !matches!(slot, Slot::Failed(_)));
        let viewer = self.pictures.viewer.as_ref();
        if viewer.is_some_and(|viewer| viewer.full.is_none()) {
            self.load_full();
        }
    }
    /// Until the image arrives, its thumbnail is drawn in its place.
    fn load_full(&mut self) {
        let Some(picture) = self.pictures.viewer.as_ref().map(Viewer::picture) else {
            return;
        };
        let sent = self.load(&picture.clone());
        if let Some(viewer) = &mut self.pictures.viewer {
            viewer.failed = if sent { "" } else { "未连接" }.into();
        }
    }
    fn release_full(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(viewer) = &mut self.pictures.viewer else {
            return;
        };
        let small = self.pictures.slots.get(&viewer.pictures[viewer.index].id);
        if let Some(Preview { full, .. }) = viewer.full.take()
            // A small picture is its own thumbnail.
            && !matches!(small, Some(Slot::Ready(small, _)) if small.id() == full.id())
        {
            release(full, w, cx);
        }
    }
    /// The attachment in the composer, as a thumbnail when it is an image.
    pub fn attached(&self, file: &Attached, cx: &mut Context<Self>) -> AnyElement {
        let Some(preview) = &file.preview else {
            return icon("paperclip").into_any_element();
        };
        div()
            .id("attached-image")
            .mark("attached-image")
            .my_1()
            .size(px(44.))
            .flex_shrink_0()
            .rounded_md()
            .overflow_hidden()
            .cursor_pointer()
            .child(
                img(preview.small.clone())
                    .size_full()
                    .rounded_md()
                    .object_fit(ObjectFit::Cover),
            )
            .on_click(cx.listener(|this, _, w, cx| this.preview_attached(w, cx)))
            .into_any_element()
    }
    fn preview_attached(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = &self.attachment else {
            return;
        };
        let Some(preview) = &file.preview else { return };
        let picture = Picture {
            id: "attached".into(),
            name: file.name(),
            width: preview.width,
            height: preview.height,
            reference: Value::Null.into(),
        };
        // The Harness does not have this one yet.
        self.pictures.viewer = Some(Viewer {
            pictures: [picture].into(),
            index: 0,
            full: Some(preview.clone()),
            failed: SharedString::default(),
            zoom: None,
            scroll: ScrollHandle::new(),
        });
        w.focus(&self.overlay_focus, cx);
        cx.notify();
    }
    pub fn close_viewer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.release_full(w, cx);
        self.pictures.viewer = None;
        cx.notify();
    }
    fn step_viewer(&mut self, by: isize, w: &mut Window, cx: &mut Context<Self>) {
        // A single image stays. An attachment could not even be loaded again.
        let count = |viewer: &Viewer| viewer.pictures.len();
        if self.pictures.viewer.as_ref().map_or(0, count) < 2 {
            return;
        }
        self.release_full(w, cx);
        if let Some(viewer) = &mut self.pictures.viewer {
            let count = viewer.pictures.len() as isize;
            viewer.index = (viewer.index as isize + by).rem_euclid(count) as usize;
            viewer.zoom = None;
        }
        self.load_full();
        cx.notify();
    }
    fn zoom_viewer(&mut self, factor: Option<f32>, w: &Window, cx: &mut Context<Self>) {
        if let Some(viewer) = &mut self.pictures.viewer {
            let picture = &viewer.pictures[viewer.index];
            let fitted = fit(picture, stage(w).width.into(), stage(w).height.into());
            let current = viewer
                .zoom
                .unwrap_or(f32::from(fitted.width) / picture.width);
            viewer.zoom = factor.map(|factor| (current * factor).clamp(0.05, 8.));
            cx.notify();
        }
    }
    pub fn viewer(&self, w: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let viewer = self.pictures.viewer.as_ref()?;
        let picture = viewer.pictures[viewer.index].clone();
        let (zoom, count, index) = (viewer.zoom, viewer.pictures.len(), viewer.index);
        let scroll = viewer.scroll.clone();
        let room = stage(w);
        let shown = match zoom {
            Some(zoom) => size(px(picture.width * zoom), px(picture.height * zoom)),
            None => fit(&picture, room.width.into(), room.height.into()),
        };
        let percent = f32::from(shown.width) / picture.width * 100.;
        let small = match self.pictures.slots.get(&picture.id) {
            Some(Slot::Ready(small, _)) => Some(small),
            _ => None,
        };
        let full = viewer.full.as_ref();
        let body = match full.map(|preview| &preview.full).or(small) {
            Some(image) => img(image.clone())
                .w(shown.width)
                .h(shown.height)
                .object_fit(ObjectFit::Fill)
                .into_any_element(),
            None => div()
                .text_color(white())
                .child("加载中…")
                .into_any_element(),
        };
        let state = match full {
            Some(preview) if preview.still => "动画过大，只显示第一帧".into(),
            Some(_) => SharedString::default(),
            None if viewer.failed.is_empty() => "加载原图…".into(),
            None => format!("原图无法加载 · {}", viewer.failed).into(),
        };
        let tool =
            |id: &'static str, pic: &'static str| button(id, pic, "").bg(white()).rounded_full();
        let name = if picture.name.is_empty() {
            format!("图片 {}", index + 1)
        } else {
            picture.name.clone()
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .track_focus(&self.overlay_focus)
                .bg(rgba(0x101318f0))
                .flex()
                .flex_col()
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, w, cx| {
                    match event.keystroke.key.as_str() {
                        "escape" => this.close_viewer(w, cx),
                        "left" => this.step_viewer(-1, w, cx),
                        "right" => this.step_viewer(1, w, cx),
                        "+" | "=" => this.zoom_viewer(Some(1.25), w, cx),
                        "-" => this.zoom_viewer(Some(0.8), w, cx),
                        "0" => this.zoom_viewer(None, w, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                }))
                .child(
                    row()
                        .h(px(56.))
                        .px_4()
                        .flex_shrink_0()
                        .text_color(white())
                        .child(div().truncate().min_w_0().child(name))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0xb5bbc5))
                                .child(format!("{} × {}", picture.width, picture.height)),
                        )
                        .child(div().text_xs().text_color(rgb(0xb5bbc5)).child(state))
                        .child(fill())
                        .when(count > 1, |x| {
                            x.child(tool("previous-picture", "chevron-left").on_click(
                                cx.listener(|this, _, w, cx| this.step_viewer(-1, w, cx)),
                            ))
                            .child(div().text_sm().child(format!("{} / {count}", index + 1)))
                            .child(
                                tool("next-picture", "chevron-right").on_click(
                                    cx.listener(|this, _, w, cx| this.step_viewer(1, w, cx)),
                                ),
                            )
                        })
                        .child(tool("zoom-out", "zoom-out").on_click(
                            cx.listener(|this, _, w, cx| this.zoom_viewer(Some(0.8), w, cx)),
                        ))
                        .child(
                            div()
                                .id("zoom-fit")
                                .w(px(48.))
                                .text_center()
                                .text_sm()
                                .cursor_pointer()
                                .child(format!("{percent:.0}%"))
                                .on_click(
                                    cx.listener(|this, _, w, cx| this.zoom_viewer(None, w, cx)),
                                ),
                        )
                        .child(tool("zoom-in", "zoom-in").on_click(
                            cx.listener(|this, _, w, cx| this.zoom_viewer(Some(1.25), w, cx)),
                        ))
                        .child(
                            tool("close-picture", "close")
                                .mark("close-picture")
                                .on_click(cx.listener(|this, _, w, cx| this.close_viewer(w, cx))),
                        ),
                )
                .child(
                    div()
                        .id("picture-stage")
                        .flex_1()
                        .min_h_0()
                        .overflow_scroll()
                        .track_scroll(&scroll)
                        .on_click(cx.listener(|this, _, w, cx| this.close_viewer(w, cx)))
                        .child(
                            div()
                                .min_w_full()
                                .min_h_full()
                                .w(shown.width)
                                .h(shown.height)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(body),
                        ),
                ),
        )
    }
}

fn stage(w: &Window) -> Size<Pixels> {
    let view = w.viewport_size();
    size(
        (view.width - px(48.)).max(px(100.)),
        (view.height - px(88.)).max(px(100.)),
    )
}

#[cfg(test)]
mod tests {
    use super::{Image, KEPT, Preview, SMALL, Slot, Store, fit};
    use crate::calls::Picture;
    use gpui::{ImageFormat, SharedString, px, size};
    use image::{DynamicImage, ImageFormat as Kind, codecs::gif::GifEncoder};
    use serde_json::json;
    use std::{io::Cursor, sync::Arc};
    fn picture(id: &str, width: u32, height: u32) -> Picture {
        Picture::read(&json!({"attachment":{"attachmentId":id,"width":width,"height":height}}))
            .unwrap()
    }
    fn file(width: u32, height: u32, kind: Kind) -> Vec<u8> {
        let mut bytes = Vec::new();
        DynamicImage::new_rgb8(width, height)
            .write_to(&mut Cursor::new(&mut bytes), kind)
            .unwrap();
        bytes
    }
    fn pixels(image: &Image) -> (u32, u32) {
        let image = image::load_from_memory(image.bytes()).unwrap();
        (image.width(), image.height())
    }
    #[test]
    fn small_images_keep_their_size() {
        assert_eq!(
            fit(&picture("a", 40, 20), 240., 180.),
            size(px(40.), px(20.))
        );
        assert_eq!(
            fit(&picture("a", 960, 180), 240., 180.),
            size(px(240.), px(45.))
        );
    }
    #[test]
    fn lists_draw_a_small_copy() {
        let bytes = file(2048, 1024, Kind::Png);
        let preview = Preview::read(ImageFormat::Png, bytes.clone()).unwrap();
        assert_eq!((preview.width, preview.height), (2048., 1024.));
        assert_eq!(preview.full.bytes(), bytes);
        assert_eq!(pixels(&preview.small), (480, 240));
        // Nothing is gained by copying these.
        let small = Preview::read(ImageFormat::Jpeg, file(SMALL.0, 9, Kind::Jpeg)).unwrap();
        assert!(Arc::ptr_eq(&small.full, &small.small));
        // Frames of an animation would all be kept.
        let moving = Preview::read(ImageFormat::Gif, file(40, 30, Kind::Gif)).unwrap();
        assert_eq!(moving.small.format(), ImageFormat::Png);
        assert_eq!(pixels(&moving.small), (40, 30));
        assert!(Preview::read(ImageFormat::Png, b"no image".to_vec()).is_err());
    }
    /// Frames of a WebP file, each of which is a file of its own.
    fn animated_webp(width: u32, height: u32, frames: usize) -> Vec<u8> {
        let chunk = |name: &[u8], data: &[u8]| {
            let size = (data.len() as u32).to_le_bytes();
            [name, &size, data, &vec![0; data.len() % 2]].concat()
        };
        let small = |n: u32| n.to_le_bytes()[..3].to_vec();
        let size = [small(width - 1), small(height - 1)].concat();
        let still = file(width, height, Kind::WebP)[12..].to_vec();
        let mut body = b"WEBP".to_vec();
        body.extend(chunk(b"VP8X", &[&[2, 0, 0, 0][..], &size].concat()));
        body.extend(chunk(b"ANIM", &[0; 6]));
        for _ in 0..frames {
            let frame = [&[0; 6][..], &size, &small(40), &[0], &still].concat();
            body.extend(chunk(b"ANMF", &frame));
        }
        chunk(b"RIFF", &body)
    }
    #[test]
    fn decoded_pictures_have_a_limit() {
        let mut moving = Vec::new();
        let frame = || image::Frame::new(DynamicImage::new_rgb8(20, 10).into_rgba8());
        GifEncoder::new(&mut moving)
            .encode_frames([frame(), frame(), frame()])
            .unwrap();
        let webp = animated_webp(20, 10, 3);
        for (format, bytes) in [(ImageFormat::Gif, moving), (ImageFormat::Webp, webp)] {
            let read = |most: f32| Preview::within(most, format, bytes.clone());
            let whole = read(600.).unwrap();
            assert!(!whole.still && whole.full.format() == format);
            let first = read(599.).unwrap();
            assert!(first.still && first.full.format() == ImageFormat::Png);
            assert_eq!(pixels(&first.full), (20, 10));
            assert!(read(199.).is_err(), "one frame is too large already");
        }
        // This one does not move.
        let still = file(20, 10, Kind::WebP);
        let still = Preview::within(200., ImageFormat::Webp, still).unwrap();
        assert!(!still.still);
    }
    /// Cameras store how they were held beside the pixels.
    #[test]
    fn a_photo_is_drawn_upright() {
        let mut photo = file(600, 400, Kind::Jpeg);
        // One entry of a TIFF directory: orientation, turned by 90 degrees.
        let mut exif = b"\xff\xe1\0\x22Exif\0\0II*\0\x08\0\0\0\x01\0".to_vec();
        exif.extend(b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0");
        photo.splice(2..2, exif);
        let preview = Preview::read(ImageFormat::Jpeg, photo).unwrap();
        assert_eq!((preview.width, preview.height), (400., 600.));
        assert_eq!(pixels(&preview.small), (240, 360));
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    mod window {
        use super::{file, *};
        use crate::{
            harness::{Job, Update},
            pictures::Attached,
            screens::Stage,
            timeline::Batch,
        };
        use std::sync::mpsc::Receiver;

        /// Pictures that were asked for since the last call.
        fn wanted(jobs: &Receiver<Job>) -> Vec<Arc<str>> {
            let pictures = jobs.try_iter().filter_map(|job| match job {
                Job::Picture(_, picture) => Some(picture.id),
                _ => None,
            });
            pictures.collect()
        }
        fn read(height: u32) -> Preview {
            Preview::read(ImageFormat::Png, file(1000, height, Kind::Png)).unwrap()
        }
        fn arrive(stage: &mut Stage, id: &str, preview: &Preview) {
            stage.tell(Update::Picture(id.into(), Ok(preview.clone())));
        }
        /// A message with pictures at the end of the conversation.
        fn send(stage: &mut Stage, ids: &[&str]) {
            let picture = |id: &&str| json!({"type":"image","attachment":{"attachmentId":id,"width":1000,"height":800}});
            let content: Vec<_> = ids.iter().map(picture).collect();
            let message = json!({"seq":900_001,"time":1,"type":"user/message",
                "data":{"content":content,"source":{"kind":"user"}}});
            let batch = Batch::read(&message);
            let epoch = stage.act(|app, _, _| app.epoch);
            let event = Update::Event(epoch, 900_001, "user/message".into(), batch, json!(null));
            stage.tell(event);
            stage.act(|app, _, _| app.list.scroll_to_end());
            stage.shows("");
        }

        /// A session can hold many screenshots of 16 MB each.
        #[test]
        fn only_the_viewer_decodes_the_full_image() {
            let (mut stage, jobs) = Stage::alone();
            let (a, b) = (read(800), read(801));
            let images = [&a.small, &b.small, &a.full, &b.full];
            let decoded = |stage: &mut Stage| {
                stage.shows("");
                stage.act(|_, _, cx| images.map(|image| image.is_asset_cached(cx)))
            };
            let ids = |ids: &[&str]| ids.iter().map(|id| Arc::from(*id)).collect::<Vec<_>>();
            send(&mut stage, &["a", "b"]);
            assert_eq!(wanted(&jobs), ids(&["a", "b"]));
            arrive(&mut stage, "a", &a);
            arrive(&mut stage, "b", &b);
            assert_eq!(decoded(&mut stage), [true, true, false, false]);
            stage.click("picture-a");
            assert_eq!(wanted(&jobs), ids(&["a"]));
            arrive(&mut stage, "a", &a);
            assert_eq!(decoded(&mut stage), [true, true, true, false]);
            stage.key("right");
            assert_eq!(wanted(&jobs), ids(&["b"]));
            arrive(&mut stage, "b", &b);
            assert_eq!(decoded(&mut stage), [true, true, false, true]);
            stage.click("close-picture");
            assert_eq!(decoded(&mut stage), [true, true, false, false]);
            assert!(wanted(&jobs).is_empty(), "nothing is loaded again");
        }
        #[test]
        fn a_large_group_of_pictures_is_loaded_once() {
            let (mut stage, jobs) = Stage::alone();
            let ids: Vec<_> = (0..KEPT + 40).map(|i| i.to_string()).collect();
            let ids: Vec<_> = ids.iter().map(String::as_str).collect();
            send(&mut stage, &ids);
            let small = Preview::read(ImageFormat::Png, file(9, 9, Kind::Png)).unwrap();
            let first = wanted(&jobs);
            assert_eq!(first.len(), ids.len());
            first.iter().for_each(|id| arrive(&mut stage, id, &small));
            stage.shows("");
            assert!(wanted(&jobs).is_empty());
            // Somewhere else, only some of them stay in memory.
            stage.act(|app, _, _| app.list.scroll_to(gpui::ListOffset::default()));
            for _ in 0..3 {
                stage.shows("");
            }
            assert_eq!(stage.act(|app, _, _| app.pictures.recent.len()), KEPT);
        }
        /// The new connection does not know what the old one was asked for.
        #[test]
        fn an_open_picture_is_loaded_again_after_a_reconnect() {
            let (mut stage, jobs) = Stage::alone();
            send(&mut stage, &["a"]);
            arrive(&mut stage, "a", &read(800));
            stage.click("picture-a");
            stage.act(|app, _, cx| {
                let jobs = app.jobs.take();
                app.offline("测试".into(), cx);
                app.jobs = jobs;
                let viewer = app.pictures.viewer.as_ref().unwrap();
                assert!(!viewer.failed.is_empty(), "it looks as if it still loads");
            });
            wanted(&jobs);
            stage.tell(Update::Ready("http://127.0.0.1:1/?token=b".into()));
            assert_eq!(wanted(&jobs), [Arc::from("a")]);
        }
        /// Without a connection, no picture can be loaded. Later it can.
        #[test]
        fn a_picture_drawn_offline_is_loaded_after_a_reconnect() {
            let (mut stage, jobs) = Stage::alone();
            send(&mut stage, &["a", "b"]);
            arrive(&mut stage, "b", &read(800));
            let sender = stage.act(|app, _, cx| {
                app.url = "http://127.0.0.1:1/?token=a".into();
                let jobs = app.jobs.take();
                app.offline("测试".into(), cx);
                cx.notify();
                jobs
            });
            stage.shows("");
            assert!(stage.act(|app, _, _| matches!(app.pictures.slots["a"], Slot::Failed(_))));
            wanted(&jobs);
            stage.act(|app, _, _| app.jobs = sender);
            stage.tell(Update::Ready("http://127.0.0.1:1/?token=b".into()));
            send(&mut stage, &["a", "b"]);
            assert_eq!(wanted(&jobs), [Arc::from("a")]);
        }
        fn path() -> std::path::PathBuf {
            std::env::temp_dir().join(format!("dsh-{}.png", uuid::Uuid::new_v4()))
        }
        /// Attach an image. Returns its thumbnail.
        fn attach(stage: &mut Stage, path: &std::path::Path, width: u32) -> Arc<Image> {
            std::fs::write(path, file(width, 400, Kind::Png)).unwrap();
            let attached = Attached::read(path.into());
            std::fs::remove_file(path).unwrap();
            let small = attached.preview.as_ref().unwrap().small.clone();
            stage.act(|app, w, cx| app.add_file(attached, w, cx));
            small
        }
        fn write(stage: &mut Stage, text: &'static str) {
            stage.act(|app, w, cx| {
                app.composer
                    .update(cx, |input, cx| input.set_value(text, w, cx));
            });
        }
        /// A message can arrive with a second try. Then the first one is not
        /// needed any more, and neither is its thumbnail.
        #[test]
        fn a_draft_that_arrived_frees_its_thumbnail() {
            let (mut stage, _jobs) = Stage::alone();
            let path = path();
            for reply in [Err(anyhow::anyhow!("timeout")), Ok(json!({}))] {
                let arrived = reply.is_ok();
                write(&mut stage, "hello");
                let small = attach(&mut stage, &path, 600);
                let cached = |stage: &mut Stage| stage.act(|_, _, cx| small.is_asset_cached(cx));
                stage.shows("");
                assert!(cached(&mut stage));
                stage.act(|app, w, cx| app.send(w, cx));
                write(&mut stage, "next");
                stage.tell(Update::Response("session/prompt", 0, reply));
                assert_eq!(stage.shows("switch-draft"), !arrived);
                assert_eq!(cached(&mut stage), !arrived);
            }
        }
        /// The reply can also come while another session is open.
        #[test]
        fn an_attachment_is_freed_once_a_command_used_it() {
            for session in ["test", "other"] {
                let (mut stage, jobs) = Stage::alone();
                let list = json!([{"name":"goal","input":{"attachments":true}}]);
                stage.tell(Update::Response("commands/list", 0, Ok(list)));
                let small = attach(&mut stage, &path(), 600);
                stage.shows("");
                let cached = |stage: &mut Stage| stage.act(|_, _, cx| small.is_asset_cached(cx));
                assert!(cached(&mut stage));
                write(&mut stage, "/goal x");
                stage.act(|app, w, cx| app.send(w, cx));
                let id = jobs.try_iter().find_map(|job| match job {
                    Job::Long(id, "commands/execute", ..) => Some(id),
                    _ => None,
                });
                stage.act(|app, w, cx| app.select(session.into(), w, cx));
                assert!(cached(&mut stage), "it is still needed if this fails");
                let done = Ok(json!({"result":{"kind":"success"}}));
                stage.tell(Update::Long(id.unwrap(), "commands/execute", done));
                assert!(!cached(&mut stage));
            }
        }
        /// The Harness does not have an attachment before it is sent.
        #[test]
        fn arrows_keep_a_single_attachment() {
            let (mut stage, jobs) = Stage::alone();
            attach(&mut stage, &path(), 600);
            stage.click("attached-image");
            for key in ["right", "left"] {
                stage.key(key);
                assert!(wanted(&jobs).is_empty());
                let shown =
                    |app: &mut crate::Desktop| app.pictures.viewer.as_ref().unwrap().full.is_some();
                assert!(stage.act(|app, _, _| shown(app)));
            }
        }
    }
    #[test]
    fn the_store_drops_the_oldest_images_and_retries_after_a_disconnect() {
        let mut store = Store::default();
        let image = |i: usize| Arc::new(Image::from_bytes(ImageFormat::Png, vec![i as u8]));
        let name = |i: usize| Arc::from(i.to_string());
        for i in 0..KEPT + 9 {
            store.insert(name(i), Ok(image(i)));
        }
        store.insert(name(0), Ok(image(0)));
        assert!(store.next_frame().is_empty(), "all of them are on screen");
        if let Some(Slot::Ready(_, drawn)) = store.slots.get("1") {
            drawn.set(9);
        }
        let dropped = store.next_frame();
        assert_eq!((dropped.len(), dropped[0].id()), (9, image(0).id()));
        assert!(!store.slots.contains_key("0") && store.slots.contains_key("1"));
        assert!(store.next_frame().is_empty(), "the rest may stay");
        store.insert("d".into(), Err(SharedString::from("断开")));
        store.slots.insert("e".into(), Slot::Loading);
        store.disconnected();
        assert_eq!(store.slots.len(), KEPT);
    }
}
