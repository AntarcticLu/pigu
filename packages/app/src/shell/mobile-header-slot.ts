import { createSignal } from "solid-js"

const [mobileHeaderPickerSlot, setMobileHeaderPickerSlot] = createSignal<HTMLElement>()

export { mobileHeaderPickerSlot, setMobileHeaderPickerSlot }
