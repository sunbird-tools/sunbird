pub(super) struct Mark {
   pub color: &'static str,
   pub svg:   &'static str,
}

pub(super) const CROWN: Mark = Mark {
   color: "#f3ba2f",
   svg:   r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
<path d="M2 7.8a1 1 0 0 1 1.6-.95L8 10l3.1-6a1 1 0 0 1 1.8 0L16 10l4.4-3.15a1 1 0 0 1 1.6.95L20.2 16H3.8zM4 17.5h16V19a1.5 1.5 0 0 1-1.5 1.5h-13A1.5 1.5 0 0 1 4 19z"/>
</svg>"#,
};

pub(super) const STAMP: Mark = Mark {
   color: "#e81225",
   svg:   r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
<path d="M12 1.5a4.5 4.5 0 0 1 4 6.55l-1.54 2.99A1 1 0 0 0 15.35 12H18a4 4 0 0 1 4 4v1.75H2V16a4 4 0 0 1 4-4h2.65a1 1 0 0 0 .89-.96L8 8.05a4.5 4.5 0 0 1 4-6.55Z"/>
<rect x="3" y="19.5" width="18" height="3" rx="1"/>
</svg>"#,
};

pub(super) const ID_BADGE: Mark = Mark {
   color: "#8d50f1",
   svg:   r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
<path fill-rule="evenodd" d="M4 5h4V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v1h4a2.5 2.5 0 0 1 2.5 2.5v11A2.5 2.5 0 0 1 20 21H4a2.5 2.5 0 0 1-2.5-2.5v-11A2.5 2.5 0 0 1 4 5Z
M10 4h4v2h-4Z M10.5 11a2.5 2.5 0 1 0-5 0 2.5 2.5 0 1 0 5 0Z M4 18a4 3.25 0 0 1 8 0Z
M13.5 10H20v2h-6.5Z M13.5 14.5h5v2h-5Z"/>
</svg>"#,
};

pub(super) const GAVEL: Mark = Mark {
   color: "#1271e8",
   svg:   r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
<g transform="translate(-.5 .6) rotate(45 14 10)">
<rect x="10" y="5" width="8" height="10" rx="1"/>
<rect x="6.5" y="4" width="2.5" height="12" rx="1"/>
<rect x="19" y="4" width="2.5" height="12" rx="1"/>
<rect x="12.2" y="14" width="3.6" height="12" rx="1.8"/>
</g></svg>"#,
};

pub(super) const HEADSET: Mark = Mark {
   color: "#0a865b",
   svg:   r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
<path d="M2 12a10 10 0 0 1 20 0v3a6 6 0 0 1-6 6h-1a2 2 0 0 1-1.75 1h-2a2 2 0 0 1 0-4h2A2 2 0 0 1 15 19h1a4 4 0 0 0 3.5-2H17a2 2 0 0 1-2-2v-3a2 2 0 0 1 2-2h2.25a7.5 7.5 0 0 0-14.5 0H7a2 2 0 0 1 2 2v3a2 2 0 0 1-2 2H5a3 3 0 0 1-3-3z"/>
</svg>"#,
};
