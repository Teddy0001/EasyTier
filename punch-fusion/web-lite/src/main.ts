import { createApp } from 'vue'
import 'easytier-frontend-lib/style.css'
import App from './App.vue'
import EasytierFrontendLib, { I18nUtils } from 'easytier-frontend-lib'
import PrimeVue from 'primevue/config'
import Aura from '@primeuix/themes/aura'
import ConfirmationService from 'primevue/confirmationservice'
import DialogService from 'primevue/dialogservice'
import ToastService from 'primevue/toastservice'

// Mirror the official web frontend's bootstrap exactly, so the shared
// RemoteManagement component finds every service it injects.
async function main() {
  await I18nUtils.loadLanguageAsync(localStorage.getItem('lang') || 'cn')

  const app = createApp(App)
  app.config.errorHandler = (err, _inst, info) => {
    console.error('[web-lite] vue error', info, err)
  }
  app.use(PrimeVue, {
    theme: {
      preset: Aura,
      options: {
        prefix: 'p',
        darkModeSelector: 'system',
        cssLayer: { name: 'primevue', order: 'tailwind-base, primevue, tailwind-utilities' },
      },
    },
    zIndex: { modal: 1100, overlay: 1200, menu: 1300, tooltip: 1400 },
  })
  app.use(ToastService)
  app.use(DialogService)
  app.use(ConfirmationService)
  app.use(EasytierFrontendLib, { skipPrimeVue: true })
  app.mount('#app')
}

main()
