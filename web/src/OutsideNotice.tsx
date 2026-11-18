// Shown instead of the agent-dependent parts when the page is open in an ordinary browser.
import { Banner } from '@astryxdesign/core/Banner'
import { useText } from './text'

export function OutsideNotice() {
  const t = useText()
  return <Banner status="info" title={t('outside.title')} description={t('outside.body', { product: __BRAND__.productName })} collapsible={false} />
}
