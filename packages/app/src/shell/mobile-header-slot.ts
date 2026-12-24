import { createSignal } from "solid-js"

const [mobileHeaderPickerSlot, setMobileHeaderPickerSlot] = createSignal<HTMLElement>()
const [mobileHeaderActionsSlot, setMobileHeaderActionsSlot] = createSignal<HTMLElement>()

export {
  mobileHeaderPickerSlot,
  setMobileHeaderPickerSlot,
  mobileHeaderActionsSlot,
  setMobileHeaderActionsSlot,
}
