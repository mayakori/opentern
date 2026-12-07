//! A protocol activation remains usable from Notification Center after the sender exits.
use windows::{
    core::{HSTRING, Result},
    Data::Xml::Dom::XmlDocument,
    UI::Notifications::{ToastNotification, ToastNotificationManager},
};

pub(crate) fn show(title: &str, message: &str, system_sound: bool) -> Result<()> {
    let doc = XmlDocument::new()?;
    let audio = if system_sound { "" } else { r#"<audio silent="true"/>"# };
    doc.LoadXml(&HSTRING::from(format!(
        r#"<toast activationType="protocol" launch="opentern-alert:history"><visual><binding template="ToastGeneric"><text/><text/></binding></visual>{audio}</toast>"#
    )))?;
    let nodes = doc.GetElementsByTagName(&HSTRING::from("text"))?;
    for (index, value) in [title, message].into_iter().enumerate() {
        nodes.Item(index as u32)?.AppendChild(&doc.CreateTextNode(&HSTRING::from(value))?)?;
    }
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from("OpenTern.Desktop"))?.Show(&toast)
}
