//! A protocol activation remains usable from Notification Center after the sender exits.
use windows::{
    Data::Xml::Dom::XmlDocument,
    UI::Notifications::{ToastNotification, ToastNotificationManager},
    core::{HSTRING, Result},
};

fn toast_xml(launch: &str, reminder: bool) -> String {
    let scenario = if reminder { r#" scenario="reminder""# } else { "" };
    let actions = if reminder {
        r#"<actions><action content="" arguments="stop" activationType="foreground"/></actions>"#
    } else {
        ""
    };
    format!(
        r#"<toast activationType="protocol" launch="{launch}"{scenario}><visual><binding template="ToastGeneric"><text/><text/></binding></visual>{actions}<audio silent="true"/></toast>"#
    )
}

pub(crate) fn show(
    title: &str,
    message: &str,
    symbol: &str,
    badge: Option<&(std::path::PathBuf, crate::toast_prices::PriceBadge)>,
    ring: Option<i64>,
    away: bool,
) -> Result<()> {
    let doc = XmlDocument::new()?;
    let mut request = crate::instance::HistoryRequest::for_symbol(symbol);
    request.ring = ring;
    let launch = request.uri();
    let reminder = away && ring.is_some();
    doc.LoadXml(&HSTRING::from(toast_xml(&launch, reminder)))?;
    if reminder {
        use windows::core::Interface;
        doc.GetElementsByTagName(&HSTRING::from("action"))?
            .Item(0)?
            .cast::<windows::Data::Xml::Dom::XmlElement>()?
            .SetAttribute(&HSTRING::from("content"), &HSTRING::from(crate::i18n::tr("Stop")))?;
    }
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
    if let Some(key) = ring {
        use windows::{
            Foundation::TypedEventHandler,
            UI::Notifications::{ToastDismissalReason, ToastDismissedEventArgs},
        };
        toast.Dismissed(&TypedEventHandler::<ToastNotification, ToastDismissedEventArgs>::new(
            move |_, args| {
                if args
                    .as_ref()
                    .is_some_and(|a| a.Reason().is_ok_and(|r| r == ToastDismissalReason::UserCanceled))
                {
                    crate::sound::stop(key);
                }
                Ok(())
            },
        ))?;
        toast.Activated(&TypedEventHandler::new(move |_, _| {
            crate::sound::stop(key);
            Ok(())
        }))?;
    }
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from("OpenTern.Desktop"))?.Show(&toast)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_away_ringing_toast_has_a_stop_action_without_a_second_sound() {
        let uri = crate::instance::HistoryRequest::for_symbol("NASDAQ:NVDA").uri();
        let plain = toast_xml(&uri, false);
        let reminder = toast_xml(&uri, true);
        for doc in [&plain, &reminder] {
            assert!(doc.contains(&uri));
            assert_eq!(doc.matches(r#"<audio silent="true"/>"#).count(), 1);
        }
        assert!(!plain.contains("<actions>"));
        assert!(reminder.contains(r#"scenario="reminder""#));
        assert!(reminder.contains(r#"arguments="stop""#));
    }
}
