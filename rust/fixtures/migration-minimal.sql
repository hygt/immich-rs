DROP TABLE IF EXISTS asset_keyframe, smart_search, asset_metadata, asset_exif, asset, "user", cluster_group, system_metadata CASCADE;

CREATE TABLE cluster_group (
  id uuid PRIMARY KEY,
  name varchar,
  "createdAt" timestamptz NOT NULL,
  "updatedAt" timestamptz NOT NULL,
  "updateId" uuid NOT NULL
);

CREATE TABLE "user" (
  id uuid PRIMARY KEY,
  email varchar NOT NULL,
  password varchar,
  "pinCode" varchar,
  "createdAt" timestamptz NOT NULL,
  "profileImagePath" varchar NOT NULL DEFAULT '',
  "isAdmin" boolean NOT NULL DEFAULT false,
  "shouldChangePassword" boolean NOT NULL DEFAULT true,
  "avatarColor" varchar,
  "deletedAt" timestamptz,
  "oauthId" varchar,
  "updatedAt" timestamptz NOT NULL,
  "storageLabel" varchar,
  name varchar NOT NULL DEFAULT '',
  "quotaSizeInBytes" bigint,
  "quotaUsageInBytes" bigint NOT NULL DEFAULT 0,
  status varchar NOT NULL DEFAULT 'active',
  "profileChangedAt" timestamptz NOT NULL,
  "updateId" uuid NOT NULL,
  "clusterGroupId" uuid NOT NULL
);

CREATE TABLE asset (
  id uuid PRIMARY KEY,
  "ownerId" uuid NOT NULL,
  type varchar NOT NULL,
  "originalPath" varchar NOT NULL,
  "fileCreatedAt" timestamptz NOT NULL,
  "fileModifiedAt" timestamptz NOT NULL,
  "isFavorite" boolean NOT NULL DEFAULT false,
  duration integer,
  checksum bytea NOT NULL,
  "livePhotoVideoId" uuid,
  "updatedAt" timestamptz NOT NULL,
  "createdAt" timestamptz NOT NULL,
  "originalFileName" varchar NOT NULL,
  thumbhash bytea,
  "isOffline" boolean NOT NULL DEFAULT false,
  "libraryId" uuid,
  "isExternal" boolean NOT NULL DEFAULT false,
  "deletedAt" timestamptz,
  "localDateTime" timestamptz NOT NULL,
  "stackId" uuid,
  "duplicateId" uuid,
  status varchar NOT NULL DEFAULT 'active',
  "updateId" uuid NOT NULL,
  visibility varchar NOT NULL DEFAULT 'timeline',
  width integer,
  height integer,
  "isEdited" boolean NOT NULL DEFAULT false
);

CREATE TABLE asset_exif (
  "assetId" uuid PRIMARY KEY,
  make varchar,
  model varchar,
  "exifImageWidth" integer,
  "exifImageHeight" integer,
  "fileSizeInByte" bigint,
  orientation varchar,
  "dateTimeOriginal" timestamptz,
  "modifyDate" timestamptz,
  "lensModel" varchar,
  "fNumber" double precision,
  "focalLength" double precision,
  iso integer,
  latitude double precision,
  longitude double precision,
  city varchar,
  state varchar,
  country varchar,
  description text DEFAULT '' NOT NULL,
  fps double precision,
  "exposureTime" varchar,
  "livePhotoCID" varchar,
  "timeZone" varchar,
  "projectionType" varchar,
  "profileDescription" varchar,
  colorspace varchar,
  "bitsPerSample" integer,
  "autoStackId" varchar,
  rating integer,
  "updatedAt" timestamptz NOT NULL,
  "updateId" uuid NOT NULL,
  "lockedProperties" varchar[],
  tags varchar[]
);

CREATE TABLE asset_metadata (
  "assetId" uuid NOT NULL,
  key varchar NOT NULL,
  value jsonb NOT NULL,
  "updateId" uuid NOT NULL,
  "updatedAt" timestamptz NOT NULL,
  PRIMARY KEY ("assetId", key)
);

CREATE TABLE asset_keyframe (
  "assetId" uuid PRIMARY KEY,
  pts bigint[] NOT NULL,
  "accDuration" bigint[] NOT NULL,
  "ownDuration" bigint[] NOT NULL,
  "totalDuration" bigint NOT NULL,
  "packetCount" integer NOT NULL,
  "outputFrames" integer NOT NULL
);

CREATE TABLE smart_search (
  "assetId" uuid PRIMARY KEY,
  embedding text NOT NULL
);

CREATE TABLE system_metadata (
  key varchar PRIMARY KEY,
  value text NOT NULL
);

INSERT INTO cluster_group VALUES
  ('10000000-0000-4000-8000-000000000001', 'Default', '2024-01-01T10:00:00Z', '2024-01-01T10:00:00Z', '20000000-0000-4000-8000-000000000001');

INSERT INTO "user" VALUES
  ('30000000-0000-4000-8000-000000000001', 'admin@example.com', NULL, NULL, '2024-01-01T10:00:00Z', '', true, false, NULL, NULL, NULL, '2024-01-01T10:00:00Z', NULL, 'Migration Admin', NULL, 0, 'active', '2024-01-01T10:00:00Z', '20000000-0000-4000-8000-000000000002', '10000000-0000-4000-8000-000000000001');

INSERT INTO asset VALUES
  ('40000000-0000-4000-8000-000000000001', '30000000-0000-4000-8000-000000000001', 'IMAGE', '/data/upload/asset1.jpg', '2024-01-01T12:00:00Z', '2024-01-01T12:00:00Z', false, NULL, decode('000102030405060708090a0b0c0d0e0f10111213', 'hex'), NULL, '2024-01-01T12:00:00Z', '2024-01-01T12:00:00Z', 'asset1.jpg', NULL, false, NULL, false, NULL, '2024-01-01T12:00:00Z', NULL, NULL, 'active', '20000000-0000-4000-8000-000000000003', 'timeline', 100, 80, false);

INSERT INTO asset_exif ("assetId", make, model, "exifImageWidth", "exifImageHeight", "fileSizeInByte", city, state, country, latitude, longitude, "timeZone", rating, "updatedAt", "updateId", "lockedProperties", tags) VALUES
  ('40000000-0000-4000-8000-000000000001', 'TestCam', 'Model X', 100, 80, 1234, 'Palisade', 'Colorado', 'United States', 39.115, -108.400968, 'America/Denver', 4, '2024-01-01T12:00:00Z', '20000000-0000-4000-8000-000000000004', ARRAY['city'], ARRAY['nature', 'test']);

INSERT INTO asset_metadata VALUES
  ('40000000-0000-4000-8000-000000000001', 'customKey', '{"foo":"bar"}'::jsonb, '20000000-0000-4000-8000-000000000005', '2024-01-01T12:00:00Z');

INSERT INTO asset_keyframe VALUES
  ('40000000-0000-4000-8000-000000000001', ARRAY[0,1000]::bigint[], ARRAY[1000,2000]::bigint[], ARRAY[1000,1000]::bigint[], 2000, 2, 2);

INSERT INTO smart_search VALUES
  ('40000000-0000-4000-8000-000000000001', repeat('00', 2048));

INSERT INTO system_metadata VALUES
  ('setup', '{"isComplete":true}');
