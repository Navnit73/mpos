import axios from 'axios';
import { installDesktopApi } from './desktop-api';

// Requests to /api/* are answered by the local Rust backend (see desktop-api.ts), never the network.
installDesktopApi();

export const api = axios.create({
  baseURL: '/api',
  headers: {
    'Content-Type': 'application/json',
  },
});
