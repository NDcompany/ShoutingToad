//! Accessibility, loading and phone layout checks measured in the rendered page (JavaScript
//! rendering on; the last two also need `Config::phone`, which loads the images).

use super::*;
use crate::render::{Load, Phone, Rendered};

fn tested(p: &Page) -> Option<&Rendered> {
    if !ih(p) {
        return None;
    }
    p.rendered.as_deref().filter(|r| r.a11y_tested)
}

fn phone(p: &Page) -> Option<&Phone> {
    if !ih(p) {
        return None;
    }
    p.rendered.as_deref()?.phone.as_ref()
}

fn load(p: &Page) -> Option<&Load> {
    if !ih(p) {
        return None;
    }
    p.rendered.as_deref()?.load.as_ref()
}

pub fn add(v: &mut Vec<Check>) {
    const A: &str = "Accessibility";
    add!(v, "a11y.low_contrast", A, Issue, Medium, "Low Text Contrast",
        "Text whose colour contrast with its background is below the WCAG 1.4.3 (AA) minimum: 4.5:1, or 3:1 for large text. Measured from computed styles in the rendered page; text over images or gradients is skipped, not guessed.",
        "Darken the text or lighten the background until it reaches the minimum ratio. The inspector lists the colours and ratios.",
        |p, _| tested(p).is_some_and(|r| r.contrast_fail_count > 0));
    add!(v, "a11y.focus_not_visible", A, Warning, Medium, "No Visible Keyboard Focus",
        "Elements reached with the Tab key that look the same focused and unfocused (no outline, shadow, colour or position change), often from outline:none. Keyboard users cannot see where they are (WCAG 2.4.7).",
        "Keep or add a clear :focus-visible style, such as an outline, on links, buttons and form fields.",
        |p, _| tested(p).is_some_and(|r| !r.focus_not_visible.is_empty()));
    add!(v, "a11y.click_not_keyboard", A, Warning, Medium, "Click Handlers Not Reachable by Keyboard",
        "Elements such as <div> or <span> with mouse click handlers that cannot get keyboard focus, so keyboard and switch users cannot use them (WCAG 2.1.1). Handlers delegated to the page root are not detected.",
        "Use a <button> or <a href> instead, or add tabindex=\"0\", a role and key handlers.",
        |p, _| tested(p).is_some_and(|r| !r.click_no_keyboard.is_empty()));
    add!(v, "a11y.axe", A, Issue, Medium, "WCAG Rules Failed in axe-core",
        "axe-core, the open-source accessibility engine by Deque Systems, found elements that break its rules for WCAG 2.2 level A or AA: ARIA roles and attributes, names of controls, form labels, lists, tables, frames and more. Some of its rules overlap with other checks here. Contrast has its own check.",
        "The inspector and render_details.csv list each rule, how serious it is and the first elements. Every rule is explained at dequeuniversity.com/rules/axe.",
        |p, _| ih(p) && p.rendered.as_deref().and_then(|r| r.axe.as_ref()).is_some_and(|a| !a.is_empty()));

    const M: &str = "Mobile";
    add!(v, "mobile.scrolls_sideways", M, Issue, Medium, "Page Scrolls Sideways on a Phone",
        "On a screen 390 pixels wide, part of the page is wider than the screen, so visitors have to scroll sideways or the page is shown smaller. Measured in the rendered page. Tables and other parts that scroll in a box of their own are not counted.",
        "Let wide images, tables, embeds and long words shrink or wrap (max-width:100%, overflow-x:auto on a box around tables, overflow-wrap:anywhere). The inspector lists the elements that reach past the screen.",
        |p, _| phone(p).is_some_and(|m| m.overflow_px > 0));
    add!(v, "mobile.small_tap_targets", M, Warning, Low, "Tap Targets Too Small on a Phone",
        "Links, buttons or fields smaller than 24 by 24 pixels with another one too close, on a screen 390 pixels wide, so people tap the wrong one (WCAG 2.5.8). Links inside a sentence and standard checkboxes are not counted.",
        "Add padding until each one is at least 24 by 24 pixels, or leave more room between them.",
        |p, _| phone(p).is_some_and(|m| m.small_targets > 0));
    add!(v, "mobile.small_text", M, Warning, Low, "Small Text on a Phone",
        "More than 40% of the visible text is smaller than 12 pixels on a screen 390 pixels wide, so people have to zoom in to read it.",
        "Use at least 16 pixels for body text and 12 pixels for small print.",
        |p, _| phone(p).is_some_and(|m| m.small_text_pct > 40));

    const S: &str = "Performance";
    add!(v, "performance.layout_shift", S, Warning, Medium, "Content Moves While the Page Loads",
        "Parts of the page moved while it loaded on a desktop screen (CLS above 0.1), so people lose their place or click the wrong thing. Measured once in the browser on this computer; Google uses the values of real visitors.",
        "Set width and height on images, embeds and ads, keep room for anything added later, and load fonts so that they do not change the size of the text. The inspector lists what moved.",
        |p, _| load(p).is_some_and(|l| l.cls > 0.1));
    add!(v, "performance.lcp_lazy", S, Warning, Medium, "Largest Image Loads Lazily",
        "The largest thing on the first screen is an image with loading=\"lazy\", so the browser waits until the layout is ready before it asks for the image. That delays Largest Contentful Paint.",
        "Remove loading=\"lazy\" from images on the first screen and give the largest one fetchpriority=\"high\".",
        |p, _| load(p).is_some_and(|l| l.lcp_lazy));
    add!(v, "performance.lcp_background", S, Opportunity, Low, "Largest Image Is a CSS Background",
        "The largest thing on the first screen is a CSS background image. The browser finds it only after the stylesheet has arrived, which delays Largest Contentful Paint.",
        "Use an <img> element, or add <link rel=\"preload\" as=\"image\" fetchpriority=\"high\"> for the image.",
        |p, _| load(p).is_some_and(|l| l.lcp_background));
}
