//! Text and ornaments, drawn with Direct2D over the scene.

use std::{
    cell::{OnceCell, RefCell},
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
};

use windows::{
    Win32::Graphics::{
        Direct2D::{Common::*, *},
        DirectWrite::*,
    },
    core::{Interface, Result, w},
};
use windows_numerics::{Matrix3x2, Vector2};

#[derive(Clone, Copy, PartialEq)]
pub struct Ink {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Ink {
    pub const fn hex(rgb: u32) -> Self {
        Self {
            r: (rgb >> 16) as f32 / 255.0,
            g: (rgb >> 8 & 0xFF) as f32 / 255.0,
            b: (rgb & 0xFF) as f32 / 255.0,
            a: 1.0,
        }
    }

    pub const fn fade(self, a: f32) -> Self {
        Self { a: self.a * a, ..self }
    }

    pub fn toward(self, other: Self, t: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Self {
            r: mix(self.r, other.r),
            g: mix(self.g, other.g),
            b: mix(self.b, other.b),
            a: mix(self.a, other.a),
        }
    }

    fn colour(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F { r: self.r, g: self.g, b: self.b, a: self.a }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Face {
    /// Song-style serif for Chinese, digits and small Latin.
    Song,
    /// Inscriptional capitals.
    Capitals,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Align {
    Left,
    Centre,
    Right,
}

#[derive(Clone, Copy)]
pub struct Style {
    pub face: Face,
    pub size: f32,
    pub weight: i32,
    pub spacing: f32,
    pub align: Align,
}

impl Style {
    pub const fn song(size: f32, weight: i32, spacing: f32) -> Self {
        Self { face: Face::Song, size, weight, spacing, align: Align::Centre }
    }

    pub const fn capitals(size: f32, spacing: f32) -> Self {
        Self { face: Face::Capitals, size, weight: 500, spacing, align: Align::Centre }
    }

    pub const fn align(self, align: Align) -> Self {
        Self { align, ..self }
    }
}

/// Embedded fonts, cut down to the interface's own wording. Anything else, such
/// as a path or a system message, falls back to the serifs Windows has.
pub struct Type {
    factory: IDWriteFactory5,
    fonts: IDWriteFontCollection1,
    fallback: IDWriteFontFallback,
}

impl Type {
    pub fn load() -> Result<Self> {
        const FILES: [&[u8]; 3] = [
            include_bytes!("../../assets/song-400.ttf"),
            include_bytes!("../../assets/song-600.ttf"),
            include_bytes!("../../assets/capitals.ttf"),
        ];
        unsafe {
            let factory: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let loader = factory.CreateInMemoryFontFileLoader()?;
            factory.RegisterFontFileLoader(&loader)?;
            let builder: IDWriteFontSetBuilder1 = factory.CreateFontSetBuilder()?;
            for file in FILES {
                let reference = loader.CreateInMemoryFontFileReference(
                    &factory,
                    file.as_ptr().cast(),
                    file.len() as u32,
                    None,
                )?;
                builder.AddFontFile(&reference)?;
            }
            let fonts = factory.CreateFontCollectionFromFontSet(&builder.CreateFontSet()?)?;

            let builder = factory.CreateFontFallbackBuilder()?;
            let everything = [DWRITE_UNICODE_RANGE { first: 0, last: 0x10FFFF }];
            let serifs = [w!("Noto Serif SC"), w!("STSong"), w!("SimSun")].map(|name| name.as_ptr());
            builder.AddMapping(&everything, &serifs, None, None, None, 1.0)?;
            builder.AddMappings(&factory.GetSystemFontFallback()?)?;
            let fallback = builder.CreateFontFallback()?;
            Ok(Self { factory, fonts, fallback })
        }
    }

    /// `width` turns wrapping on; without it the text is anchored at a point.
    fn lay_out(&self, text: &str, style: &Style, width: Option<f32>) -> Result<Sheet> {
        let family = match style.face {
            Face::Song => w!("Gate Song"),
            Face::Capitals => w!("Gate Capitals"),
        };
        let units: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let format = self.factory.CreateTextFormat(
                family,
                &self.fonts,
                DWRITE_FONT_WEIGHT(style.weight),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                style.size,
                w!("zh-CN"),
            )?;
            format.cast::<IDWriteTextFormat1>()?.SetFontFallback(&self.fallback)?;
            format.SetTextAlignment(match style.align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Centre => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            })?;
            if width.is_none() {
                format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            } else {
                let line = style.size * 1.75;
                format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line, line * 0.72)?;
            }
            let layout = self.factory.CreateTextLayout(&units, &format, width.unwrap_or(0.0), 0.0)?;
            if style.spacing != 0.0 {
                let half = style.spacing / 2.0;
                let all = DWRITE_TEXT_RANGE { startPosition: 0, length: units.len() as u32 };
                layout.cast::<IDWriteTextLayout1>()?.SetCharacterSpacing(half, half, 0.0, all)?;
            }
            let mut size = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut size)?;
            Ok(Sheet {
                layout,
                width: size.widthIncludingTrailingWhitespace,
                height: size.height,
                stencil: OnceCell::new(),
            })
        }
    }
}

struct Sheet {
    layout: IDWriteTextLayout,
    width: f32,
    height: f32,
    /// The text recorded once, as the source of its glow.
    stencil: OnceCell<ID2D1CommandList>,
}

/// Draws on one device; made anew with it.
pub struct Paint {
    canvas: ID2D1DeviceContext,
    letters: Rc<Type>,
    ink: ID2D1SolidColorBrush,
    rules: [ID2D1LinearGradientBrush; 2],
    glow: ID2D1Effect,
    sheets: RefCell<HashMap<u64, Rc<Sheet>>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Gold = 0,
    Ember = 1,
}

impl Paint {
    pub fn new(canvas: &ID2D1DeviceContext, letters: Rc<Type>) -> Result<Self> {
        unsafe {
            canvas.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let rule = |rgb: u32| {
                let stop = |position: f32, alpha: f32| D2D1_GRADIENT_STOP {
                    position,
                    color: Ink::hex(rgb).fade(alpha).colour(),
                };
                let stops =
                    [stop(0.0, 0.0), stop(0.32, 0.75), stop(0.5, 1.0), stop(0.68, 0.75), stop(1.0, 0.0)];
                let stops = canvas.cast::<ID2D1RenderTarget>()?.CreateGradientStopCollection(
                    &stops,
                    D2D1_GAMMA_2_2,
                    D2D1_EXTEND_MODE_CLAMP,
                )?;
                canvas.CreateLinearGradientBrush(
                    &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES::default(),
                    None,
                    &stops,
                )
            };
            Ok(Self {
                ink: canvas.CreateSolidColorBrush(&Ink::hex(0xFFFFFF).colour(), None)?,
                rules: [rule(0xC9A566)?, rule(0xC8593A)?],
                glow: canvas.CreateEffect(&CLSID_D2D1Shadow)?,
                sheets: RefCell::default(),
                canvas: canvas.clone(),
                letters,
            })
        }
    }

    fn sheet(&self, text: &str, style: &Style, width: Option<f32>) -> Option<Rc<Sheet>> {
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        (style.face, style.size.to_bits(), style.weight, style.spacing.to_bits(), style.align)
            .hash(&mut hasher);
        width.map(f32::to_bits).hash(&mut hasher);
        let key = hasher.finish();
        let mut sheets = self.sheets.borrow_mut();
        if let Some(sheet) = sheets.get(&key) {
            return Some(sheet.clone());
        }
        // Counters and percentages leave a trail of one-off texts.
        if sheets.len() > 200 {
            sheets.clear();
        }
        let sheet = Rc::new(self.letters.lay_out(text, style, width).ok()?);
        sheets.insert(key, sheet.clone());
        Some(sheet)
    }

    pub fn width(&self, text: &str, style: &Style) -> f32 {
        self.sheet(text, style, None).map_or(0.0, |sheet| sheet.width)
    }

    pub fn paragraph_height(&self, text: &str, style: &Style, width: f32) -> f32 {
        self.sheet(text, style, Some(width)).map_or(0.0, |sheet| sheet.height)
    }

    /// One line, vertically centred on `y` and anchored at `x` by its alignment.
    pub fn text(&self, text: &str, style: &Style, x: f32, y: f32, ink: Ink) {
        if let Some(sheet) = self.sheet(text, style, None) {
            self.put(&sheet, x, y, ink);
        }
    }

    /// Wrapped text whose box starts at `top` and is centred on `x`.
    pub fn paragraph(&self, text: &str, style: &Style, width: f32, x: f32, top: f32, ink: Ink) {
        if let Some(sheet) = self.sheet(text, style, Some(width)) {
            self.put(&sheet, x - width / 2.0, top, ink);
        }
    }

    fn put(&self, sheet: &Sheet, x: f32, y: f32, ink: Ink) {
        if ink.a > 0.004 {
            unsafe {
                self.ink.SetColor(&ink.colour());
                self.canvas.DrawTextLayout(
                    Vector2 { X: x, Y: y },
                    &sheet.layout,
                    &self.ink,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
        }
    }

    /// A soft light (or, with dark ink, a shadow) behind a line of text.
    pub fn halo(&self, text: &str, style: &Style, x: f32, y: f32, blur: f32, ink: Ink) {
        if ink.a <= 0.004 {
            return;
        }
        let Some(sheet) = self.sheet(text, style, None) else { return };
        if sheet.stencil.get().is_none()
            && let Ok(list) = self.record(&sheet)
        {
            let _ = sheet.stencil.set(list);
        }
        let Some(stencil) = sheet.stencil.get() else { return };
        let colour = [ink.r, ink.g, ink.b, ink.a].map(f32::to_ne_bytes);
        unsafe {
            self.glow.SetInput(0, stencil, true);
            let _ = self.glow.SetValue(
                D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION.0 as u32,
                D2D1_PROPERTY_TYPE_FLOAT,
                &blur.to_ne_bytes(),
            );
            let _ = self.glow.SetValue(
                D2D1_SHADOW_PROP_COLOR.0 as u32,
                D2D1_PROPERTY_TYPE_VECTOR4,
                colour.as_flattened(),
            );
            if let Ok(image) = self.glow.GetOutput() {
                self.canvas.DrawImage(
                    &image,
                    Some(&Vector2 { X: x, Y: y }),
                    None,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    D2D1_COMPOSITE_MODE_SOURCE_OVER,
                );
            }
        }
    }

    fn record(&self, sheet: &Sheet) -> Result<ID2D1CommandList> {
        unsafe {
            let screen = self.canvas.GetTarget()?;
            let list = self.canvas.CreateCommandList()?;
            self.canvas.SetTarget(&list);
            self.put(sheet, 0.0, 0.0, Ink::hex(0xFFFFFF));
            self.canvas.SetTarget(&screen);
            list.Close()?;
            Ok(list)
        }
    }

    pub fn line(&self, from: (f32, f32), to: (f32, f32), width: f32, ink: Ink) {
        unsafe {
            self.ink.SetColor(&ink.colour());
            self.canvas.DrawLine(
                Vector2 { X: from.0, Y: from.1 },
                Vector2 { X: to.0, Y: to.1 },
                &self.ink,
                width,
                None,
            );
        }
    }

    /// A hairline that fades out toward both ends.
    pub fn rule(&self, x: f32, y: f32, half: f32, tone: Tone, alpha: f32) {
        let brush = &self.rules[tone as usize];
        unsafe {
            brush.SetStartPoint(Vector2 { X: x - half, Y: y });
            brush.SetEndPoint(Vector2 { X: x + half, Y: y });
            brush.SetOpacity(alpha);
            self.canvas.FillRectangle(
                &D2D_RECT_F { left: x - half, top: y - 0.5, right: x + half, bottom: y + 0.5 },
                brush,
            );
        }
    }

    pub fn diamond(&self, x: f32, y: f32, radius: f32, ink: Ink) {
        const TILT: f32 = std::f32::consts::FRAC_1_SQRT_2;
        let half = radius * TILT;
        unsafe {
            self.ink.SetColor(&ink.colour());
            self.canvas.SetTransform(&Matrix3x2 {
                M11: TILT,
                M12: TILT,
                M21: -TILT,
                M22: TILT,
                M31: x,
                M32: y,
            });
            self.canvas
                .FillRectangle(&D2D_RECT_F { left: -half, top: -half, right: half, bottom: half }, &self.ink);
            self.canvas.SetTransform(&Matrix3x2::identity());
        }
    }
}
