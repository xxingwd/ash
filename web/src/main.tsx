import { render } from 'solid-js/web';
import { Route, Router } from '@solidjs/router';
import { App } from './app';
import './theme';
import './styles.css';
import './workspace.css';
import './settings.css';

render(
  () => (
    <Router>
      <Route path="*all" component={App} />
    </Router>
  ),
  document.getElementById('root')!,
);
