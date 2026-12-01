import { mount } from 'svelte';
import App from './App.svelte';
import './app.css';

const target = document.getElementById('app')!;
if (new URLSearchParams(location.search).has('file-chooser')) {
  void import('./lib/FileChooser.svelte').then(({ default: FileChooser }) => mount(FileChooser, { target }));
} else {
  mount(App, { target });
}
