//! 只监听本次焦点文本控件，事件仅用于提前唤醒短暂的重试等待。

use super::{optional, Check};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::time::Duration;
use windows::core::{implement, Ref, Result};
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationElement, IUIAutomationEventHandler, IUIAutomationEventHandler_Impl, TreeScope_Element,
    UIA_Text_TextSelectionChangedEventId, UIA_EVENT_ID,
};

#[implement(IUIAutomationEventHandler)]
struct Changed(SyncSender<()>);

impl IUIAutomationEventHandler_Impl for Changed_Impl {
    fn HandleAutomationEvent(&self, _: Ref<IUIAutomationElement>, _: UIA_EVENT_ID) -> Result<()> {
        let _ = self.0.try_send(());
        Ok(())
    }
}

pub(super) fn wait(ui: &IUIAutomation, element: &IUIAutomationElement, delay: Duration) -> Check<()> {
    let (tx, rx) = sync_channel(1);
    let handler: IUIAutomationEventHandler = Changed(tx).into();
    let event = UIA_Text_TextSelectionChangedEventId;
    unsafe {
        if optional(ui.AddAutomationEventHandler(event, element, TreeScope_Element, None, &handler))?.is_some() {
            let _ = rx.recv_timeout(delay);
            optional(ui.RemoveAutomationEventHandler(event, element, &handler))?;
        } else {
            std::thread::sleep(delay);
        }
    }
    Ok(())
}
