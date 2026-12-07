//! A protocol activation remains usable from Notification Center after the sender exits.
use windows::{
    Data::Xml::Dom::XmlDocument,
    UI::Notifications::{ToastNotification, ToastNotificationManager},
    core::{HSTRING, Result},
};

pub(crate) fn show(
    title: &str,
    message: &str,
    system_sound: bool,
    symbol: &str,
    badge: Option<&(std::path::PathBuf, crate::toast_prices::PriceBadge)>,
) -> Result<()> {
    let doc = XmlDocument::new()?;
    let audio = if system_sound { "" } else { r#"<audio silent="true"/>"# };
    let launch = crate::instance::HistoryRequest::for_symbol(symbol).uri();
    doc.LoadXml(&HSTRING::from(format!(
        r#"<toast activationType="protocol" launch="{launch}"><visual><binding template="ToastGeneric"><text/><text/></binding></visual>{audio}</toast>"#
    )))?;
    let card = badge.and_then(|(dir, badge)| badge.image_uri(dir).map(|uri| (badge, uri)));
    let body = card.as_ref().map_or(message, |(badge, _)| badge.caption.as_str());
    let nodes = doc.GetElementsByTagName(&HSTRING::from("text"))?;
    for (index, value) in [title, body].into_iter().enumerate() {
        nodes
            .Item(index as u32)?
            .AppendChild(&doc.CreateTextNode(&HSTRING::from(value))?)?;
    }
    if let Some((badge, uri)) = card {
        let image = doc.CreateElement(&HSTRING::from("image"))?;
        image.SetAttribute(&HSTRING::from("src"), &HSTRING::from(uri))?;
        let alt = [("Alert level", badge.level), ("Market price", badge.market)]
            .into_iter()
            .filter_map(|(label, value)| value.map(|v| format!("{} {}", crate::i18n::tr(label), crate::alerts::num(v))))
            .collect::<Vec<_>>()
            .join(" · ");
        image.SetAttribute(&HSTRING::from("alt"), &HSTRING::from(alt))?;
        doc.GetElementsByTagName(&HSTRING::from("binding"))?
            .Item(0)?
            .AppendChild(&image)?;
    }
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from("OpenTern.Desktop"))?.Show(&toast)
}
