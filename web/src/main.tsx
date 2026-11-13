import { render } from 'solid-js/web';
import { Route, Router } from '@solidjs/router';
import { App } from './app';
import { requestNotificationsOnFirstOpen } from './notifications';
import { installViewportSync } from './viewport';
import './theme';
import './form-controls.css';
import './styles.css';
import './workspace.css';
import './settings.css';

installViewportSync();
requestNotificationsOnFirstOpen();

render(
  () => (
    <Router>
      <Route path="*all" component={App} />
    </Router>
  ),
  document.getElementById('root')!,
);
