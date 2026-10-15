import { render } from 'solid-js/web';
import { App } from './app';
import './theme';
import './styles.css';
import './workspace.css';
import './settings.css';

render(() => <App />, document.getElementById('root')!);
