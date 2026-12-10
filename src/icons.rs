use topcoat::{icon::IconData, view::svg::ViewBox};

const VB24: ViewBox = ViewBox::new(0.0, 0.0, 24.0, 24.0);

pub const SPARKLES: IconData = IconData::unescaped_unchecked(
    VB24,
    r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="M11.017 2.814a1 1 0 0 1 1.966 0l1.051 5.558a2 2 0 0 0 1.594 1.594l5.558 1.051a1 1 0 0 1 0 1.966l-5.558 1.051a2 2 0 0 0-1.594 1.594l-1.051 5.558a1 1 0 0 1-1.966 0l-1.051-5.558a2 2 0 0 0-1.594-1.594l-5.558-1.051a1 1 0 0 1 0-1.966l5.558-1.051a2 2 0 0 0 1.594-1.594z"/><path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" d="M20 2v4M22 4h-4M4 18v2M5 19H3"/>"#,
);

pub const PLUS: IconData = IconData::unescaped_unchecked(
    VB24,
    r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" d="M12 5v14M5 12h14"/>"#,
);

pub const TRASH: IconData = IconData::unescaped_unchecked(
    VB24,
    r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="M3 6h18M8 6V4a1 1 0 0 1 1-1h6a1 1 0 0 1 1 1v2m3 0v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6z"/>"#,
);

pub const SEND: IconData = IconData::unescaped_unchecked(
    VB24,
    r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="m5 12 7-7 7 7M12 19V5"/>"#,
);

pub const IMAGE_PLUS: IconData = IconData::unescaped_unchecked(
    VB24,
    r#"<rect width="18" height="18" x="3" y="3" rx="2" ry="2" fill="none" stroke="currentColor" stroke-width="2"/><circle cx="9" cy="9" r="2" fill="none" stroke="currentColor" stroke-width="2"/><path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"/>"#,
);

pub const FILM: IconData = IconData::unescaped_unchecked(
    VB24,
    r#"<rect width="18" height="18" x="3" y="3" rx="2" fill="none" stroke="currentColor" stroke-width="2"/><path fill="none" stroke="currentColor" stroke-width="2" d="M7 3v18M17 3v18M3 7.5h4M3 12h18M3 16.5h4M17 7.5h4M17 16.5h4"/>"#,
);

pub const WAND: IconData = IconData::unescaped_unchecked(
    VB24,
    r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="m21.64 3.64-1.28-1.28a1.21 1.21 0 0 0-1.72 0L2.36 18.64a1.21 1.21 0 0 0 0 1.72l1.28 1.28a1.2 1.2 0 0 0 1.72 0L21.64 5.36a1.2 1.2 0 0 0 0-1.72M14 7l3 3"/>"#,
);

pub const DOWNLOAD: IconData = IconData::unescaped_unchecked(
    VB24,
    r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3"/>"#,
);

pub const CPU: IconData = IconData::unescaped_unchecked(
    VB24,
    r#"<rect width="16" height="16" x="4" y="4" rx="2" fill="none" stroke="currentColor" stroke-width="2"/><rect width="6" height="6" x="9" y="9" rx="1" fill="none" stroke="currentColor" stroke-width="2"/><path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" d="M15 2v2M15 20v2M2 15h2M2 9h2M20 15h2M20 9h2M9 2v2M9 20v2"/>"#,
);

pub const LAYERS: IconData = IconData::unescaped_unchecked(
    VB24,
    r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="m12.83 2.18a2 2 0 0 0-1.66 0L2.6 6.08a1 1 0 0 0 0 1.83l8.58 3.91a2 2 0 0 0 1.66 0l8.58-3.9a1 1 0 0 0 0-1.83Z"/><path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="m22 17.65-9.17 4.16a2 2 0 0 1-1.66 0L2 17.65M22 12.65l-9.17 4.16a2 2 0 0 1-1.66 0L2 12.65"/>"#,
);

pub const X_CLOSE: IconData = IconData::unescaped_unchecked(
    VB24,
    r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="M18 6 6 18M6 6l12 12"/>"#,
);

pub const STAR: IconData = IconData::unescaped_unchecked(
    VB24,
    r#"<polygon fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" points="12 2 15.09 8.26 22 9.27 17 14.14 18.18 21.02 12 17.77 5.82 21.02 7 14.14 2 9.27 8.91 8.26 12 2"/>"#,
);

pub const STAR_FILLED: IconData = IconData::unescaped_unchecked(
    VB24,
    r#"<polygon fill="currentColor" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" points="12 2 15.09 8.26 22 9.27 17 14.14 18.18 21.02 12 17.77 5.82 21.02 7 14.14 2 9.27 8.91 8.26 12 2"/>"#,
);

pub const GRID: IconData = IconData::unescaped_unchecked(
    VB24,
    r#"<rect width="7" height="7" x="3" y="3" rx="1" fill="none" stroke="currentColor" stroke-width="2"/><rect width="7" height="7" x="14" y="3" rx="1" fill="none" stroke="currentColor" stroke-width="2"/><rect width="7" height="7" x="14" y="14" rx="1" fill="none" stroke="currentColor" stroke-width="2"/><rect width="7" height="7" x="3" y="14" rx="1" fill="none" stroke="currentColor" stroke-width="2"/>"#,
);

pub const MUSIC: IconData = IconData::unescaped_unchecked(
    VB24,
    r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="M9 18V5l12-2v13"/><circle cx="6" cy="18" r="3" fill="none" stroke="currentColor" stroke-width="2"/><circle cx="18" cy="16" r="3" fill="none" stroke="currentColor" stroke-width="2"/>"#,
);
