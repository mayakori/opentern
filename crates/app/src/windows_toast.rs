//! A protocol activation remains usable from Notification Center after the sender exits.
use windows::{
    core::{HSTRING, Result},
    Data::Xml::Dom::XmlDocument,
    UI::Notifications::{ToastNotification, ToastNotificationManager},
};

pub(crate) fn show(
    title: &str, message: &str, system_sound: bool,
    badge: Option<&(std::path::PathBuf, crate::toast_prices::PriceBadge)>,
) -> Result<()> {
    let doc = XmlDocument::new()?;
    let audio = if system_sound { "" } else { r#"<audio silent="true"/>"# };
    doc.LoadXml(&HSTRING::from(format!(
        r#"<toast activationType="protocol" launch="opentern-alert:history"><visual><binding template="ToastGeneric"><text/><text/></binding></visual>{audio}</toast>"#
    )))?;
    let nodes = doc.GetElementsByTagName(&HSTRING::from("text"))?;
    for (index, value) in [title, message].into_iter().enumerate() {
        nodes.Item(index as u32)?.AppendChild(&doc.CreateTextNode(&HSTRING::from(value))?)?;
    }
    if let Some((dir, badge)) = badge
        && let Some(uri) = badge.image_uri(dir)
    {
        let image = doc.CreateElement(&HSTRING::from("image"))?;
        image.SetAttribute(&HSTRING::from("src"), &HSTRING::from(uri))?;
        image.SetAttribute(&HSTRING::from("alt"), &HSTRING::from(message.lines().next().unwrap_or(message)))?;
        doc.GetElementsByTagName(&HSTRING::from("binding"))?.Item(0)?.AppendChild(&image)?;
    }
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from("OpenTern.Desktop"))?.Show(&toast)
}
