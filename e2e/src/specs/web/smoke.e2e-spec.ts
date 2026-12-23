import { LoginResponseDto } from '@immich/sdk';
import { expect, test } from '@playwright/test';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { app, testAssetDir, utils } from 'src/utils.js';

test.describe.configure({ mode: 'serial' });

test.describe('Web smoke', () => {
  let admin: LoginResponseDto;

  test.beforeAll(() => {
    utils.initSdk();
  });

  test.beforeEach(async () => {
    await utils.resetDatabase();
    admin = await utils.adminSetup({ onboarding: true });
    const response = await fetch(`${app}/users/me/onboarding`, {
      method: 'PUT',
      headers: {
        authorization: `Bearer ${admin.accessToken}`,
        'content-type': 'application/json',
      },
      body: JSON.stringify({ isOnboarded: true }),
    });
    expect(response.ok).toBe(true);
  });

  test('login, browse timeline, and open the asset viewer', async ({ page }) => {
    const asset = await utils.createAsset(admin.accessToken, {
      assetData: {
        bytes: await readFile(join(testAssetDir, 'albums/nature/silver_fir.jpg')),
        filename: 'silver_fir.jpg',
      },
    });
    await utils.waitForQueueFinish(admin.accessToken, 'thumbnailGeneration');

    await page.goto('/auth/login?autoLaunch=0');
    await page.getByLabel('Email').fill('admin@immich.cloud');
    await page.getByLabel('Password', { exact: true }).fill('password');
    await page.getByRole('button', { name: 'Login', exact: true }).click();

    await expect(page).toHaveURL(/\/photos/);
    await expect(page.locator('#sidebar')).toContainText('Server Online');
    const thumbnail = page.locator(`img[src*="/api/assets/${asset.id}"]`).first();
    await expect(thumbnail).toBeVisible({ timeout: 15_000 });

    await thumbnail.click();
    await expect(page).toHaveURL(new RegExp(`/photos/${asset.id}`));
    await expect(page.getByTestId('viewer-content')).toBeVisible({ timeout: 15_000 });
  });

  test('upload an asset from the timeline and see it appear', async ({ context, page }) => {
    await utils.setAuthCookies(context, admin.accessToken);
    await page.goto('/photos');
    await expect(page.locator('#sidebar')).toContainText('Server Online');

    const uploadResponsePromise = page.waitForResponse(
      (response) =>
        response.url().endsWith('/api/assets') && response.request().method() === 'POST' && response.status() === 201,
      { timeout: 30_000 },
    );
    const [chooser] = await Promise.all([
      page.waitForEvent('filechooser'),
      page.getByRole('button', { name: 'Upload', exact: true }).first().click(),
    ]);
    await chooser.setFiles(join(testAssetDir, 'albums/nature/wood_anemones.jpg'));
    const uploadResponse = await uploadResponsePromise;
    const uploaded = await uploadResponse.json();
    expect(uploaded.id).toBeTruthy();
    expect(uploaded.status).toBe('created');

    await expect(page.locator(`img[src*="/api/assets/${uploaded.id}"]`).first()).toBeVisible({
      timeout: 30_000,
    });
  });

  test('search metadata from the navigation search bar', async ({ context, page }) => {
    const asset = await utils.createAsset(admin.accessToken, {
      assetData: {
        bytes: await readFile(join(testAssetDir, 'formats/jpg/el_torcal_rocks.jpg')),
        filename: 'rocks-smoke.jpg',
      },
    });
    await utils.createAsset(admin.accessToken, {
      assetData: {
        bytes: await readFile(join(testAssetDir, 'albums/nature/wood_anemones.jpg')),
        filename: 'wood-anemones.jpg',
      },
    });
    await utils.waitForQueueFinish(admin.accessToken, 'metadataExtraction');
    await utils.waitForQueueFinish(admin.accessToken, 'thumbnailGeneration');
    await utils.setAuthCookies(context, admin.accessToken);

    await page.goto('/photos');
    await expect(page.locator('#main-search-bar')).toBeVisible({ timeout: 15_000 });
    await page.evaluate(() => localStorage.setItem('searchQueryType', 'metadata'));
    await page.reload();
    await expect(page.locator('#main-search-bar')).toBeVisible({ timeout: 15_000 });
    const search = page.locator('#main-search-bar');
    await search.fill('rocks-smoke');
    await search.press('Enter');

    await expect(page).toHaveURL(/\/search\?/);
    await expect(page.locator(`img[src*="/api/assets/${asset.id}"]`).first()).toBeVisible({
      timeout: 15_000,
    });
    await expect(page.getByText('rocks-smoke')).toBeVisible();
  });

  test('browse albums and open an album', async ({ context, page }) => {
    const asset = await utils.createAsset(admin.accessToken, {
      assetData: {
        bytes: await readFile(join(testAssetDir, 'albums/nature/silver_fir.jpg')),
        filename: 'silver_fir.jpg',
      },
    });
    const album = await utils.createAlbum(admin.accessToken, {
      albumName: 'Smoke Album',
      assetIds: [asset.id],
    });
    await utils.waitForQueueFinish(admin.accessToken, 'thumbnailGeneration');
    await utils.setAuthCookies(context, admin.accessToken);

    await page.goto('/albums');
    const card = page.getByTestId('album-card').filter({ hasText: 'Smoke Album' });
    await expect(card).toBeVisible();
    await card.click();
    await expect(page).toHaveURL(new RegExp(`/albums/${album.id}`));
    await expect(page.locator('textarea').first()).toHaveValue('Smoke Album');
    await expect(page.locator(`img[src*="/api/assets/${asset.id}"]`).first()).toBeVisible({
      timeout: 15_000,
    });
  });

  test('user settings and admin pages render with server data', async ({ context, page }) => {
    await utils.setAuthCookies(context, admin.accessToken);

    await page.goto('/user-settings');
    await expect(page).toHaveURL('/user-settings');
    await expect(page.getByText('App Settings', { exact: true }).first()).toBeVisible();

    await page.goto('/admin/users');
    await expect(page).toHaveURL('/admin/users');
    await expect(page.getByText('admin@immich.cloud')).toBeVisible();

    await page.goto('/admin/system-settings');
    await expect(page).toHaveURL(/\/admin\/system-settings/);
    await expect(page.getByText('Machine Learning Settings', { exact: true }).first()).toBeVisible();

    await page.goto('/admin/queues');
    await expect(page).toHaveURL(/\/admin\/queues/);
    await expect(page.getByTestId('queue-card').first()).toBeVisible();
    await expect(page.getByText('Generate Thumbnails', { exact: true }).first()).toBeVisible();
  });
});
